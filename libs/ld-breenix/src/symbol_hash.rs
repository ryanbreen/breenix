use core::cell::OnceCell;

use crate::elf::{Bytes, Image};
use crate::work::count;
use crate::{Error, ErrorKind};

// ELF gABI §8.5 and Ali Bahrami's GNU Hash ELF Sections.
#[derive(Debug, Clone, Copy)]
pub(crate) enum SymbolHash<'a> {
    Sysv {
        table: Bytes<'a>,
        buckets: u32,
    },
    Gnu {
        table: Bytes<'a>,
        buckets: u32,
        bucket_offset: u64,
        first_symbol: u64,
        bloom_mask: u32,
        shift: u32,
    },
}

impl<'a> SymbolHash<'a> {
    pub(crate) fn name_hash(&self, query: &SymbolName<'_>) -> u32 {
        match self {
            Self::Gnu { .. } => query.gnu(),
            Self::Sysv { .. } => query.sysv(),
        }
    }

    pub(crate) fn sysv_count(header: Bytes<'a>) -> Result<u64, Error<'a>> {
        let count = u64::from(header.u32(4)?);
        if header.u32(0)? == 0 || count == 0 {
            return Err(header.error(ErrorKind::InvalidHash));
        }
        Ok(count)
    }

    pub(crate) fn sysv(
        image: Image<'a>,
        address: u64,
        source: u64,
        header: Bytes<'a>,
        count: u64,
    ) -> Result<Self, Error<'a>> {
        let buckets = header.u32(0)?;
        let size = 4 * (2 + u64::from(buckets) + count);
        let table = image.file_at(address, size, source)?;
        Ok(Self::Sysv { table, buckets })
    }

    pub(crate) fn gnu(
        image: Image<'a>,
        address: u64,
        source: u64,
        sysv_count: Option<u64>,
    ) -> Result<(Self, u64), Error<'a>> {
        let header = image.file_at(address, 16, source)?;
        let buckets = header.u32(0)?;
        let first_symbol = u64::from(header.u32(4)?);
        let bloom_words = header.u32(8)?;
        let shift = header.u32(12)?;
        let invalid = || header.error(ErrorKind::InvalidHash);
        if buckets == 0 || first_symbol == 0 || !bloom_words.is_power_of_two() || shift >= u32::BITS
        {
            return Err(invalid());
        }

        let bucket_offset = 16 + 8 * u64::from(bloom_words);
        let chain_offset = bucket_offset + 4 * u64::from(buckets);
        // GNU hash has no explicit chain count. GNU-only objects end the
        // dynamic symbol table at the end of the last nonempty bucket's run.
        let count = match sysv_count {
            Some(count) => count,
            None => {
                let prefix = image.file_at(address, chain_offset, source)?;
                let mut last = 0;
                for slot in 0..u64::from(buckets) {
                    last = last.max(u64::from(prefix.u32(bucket_offset + 4 * slot)?));
                }
                if last == 0 {
                    first_symbol
                } else {
                    let relative = last.checked_sub(first_symbol).ok_or_else(invalid)?;
                    let start = address
                        .checked_add(chain_offset + 4 * relative)
                        .ok_or_else(invalid)?;
                    let length = image
                        .inspect_file_tail(start, source, |tail| {
                            tail.chunks_exact(4).position(|word| word[0] & 1 != 0)
                        })?
                        .ok_or_else(invalid)?;
                    last + length as u64 + 1
                }
            }
        };
        let chains = count.checked_sub(first_symbol).ok_or_else(invalid)?;
        let table = image.file_at(address, chain_offset + 4 * chains, source)?;
        Ok((
            Self::Gnu {
                table,
                buckets,
                bucket_offset,
                first_symbol,
                bloom_mask: bloom_words - 1,
                shift,
            },
            count,
        ))
    }

    pub(crate) fn find<T>(
        self,
        query: &SymbolName<'_>,
        count: u64,
        mut candidate: impl FnMut(u64) -> Result<Option<T>, Error<'a>>,
    ) -> Result<Option<T>, Error<'a>> {
        match self {
            Self::Gnu {
                table,
                buckets,
                bucket_offset,
                first_symbol,
                bloom_mask,
                shift,
            } => {
                let hash = query.gnu();
                let word = u64::from((hash / 64) & bloom_mask);
                let bits = (1u64 << (hash % 64)) | (1u64 << ((hash >> shift) % 64));
                if table.u64(16 + 8 * word)? & bits != bits {
                    count!(bloom_rejects += 1);
                    return Ok(None);
                }
                let bucket = bucket_offset + 4 * u64::from(hash % buckets);
                let start = u64::from(table.u32(bucket)?);
                if start == 0 {
                    count!(empty_buckets += 1);
                    return Ok(None);
                }
                if start < first_symbol || start >= count {
                    return Err(table.slice(bucket, 4)?.error(ErrorKind::InvalidHash));
                }
                let chains = bucket_offset + 4 * u64::from(buckets);
                for index in start..count {
                    let chain = table.u32(chains + 4 * (index - first_symbol))?;
                    count!(chain_steps += 1);
                    // The low bit marks the last entry of a bucket's chain.
                    if (chain ^ hash) >> 1 == 0 {
                        if let Some(found) = candidate(index)? {
                            return Ok(Some(found));
                        }
                    }
                    if chain & 1 != 0 {
                        return Ok(None);
                    }
                }
                Err(table.error(ErrorKind::InvalidHash))
            }
            Self::Sysv { table, buckets } => {
                count!(sysv_probes += 1);
                let mut link = 4 * (2 + u64::from(query.sysv() % buckets));
                // An index visited twice can't lead to an unseen definition.
                for _ in 0..count {
                    let index = u64::from(table.u32(link)?);
                    count!(sysv_steps += 1);
                    if index == 0 {
                        return Ok(None);
                    }
                    if index >= count {
                        break;
                    }
                    if let Some(found) = candidate(index)? {
                        return Ok(Some(found));
                    }
                    link = 4 * (2 + u64::from(buckets) + index);
                }
                Err(table.slice(link, 4)?.error(ErrorKind::InvalidHash))
            }
        }
    }
}

/// 33^n modulo 2^32 for n in 0..=8.
const POWERS: [u32; 9] = {
    let mut powers = [1u32; 9];
    let mut n = 1;
    while n < powers.len() {
        powers[n] = powers[n - 1].wrapping_mul(33);
        n += 1;
    }
    powers
};

/// The GNU hash: h = h * 33 + c from 5381, modulo 2^32. Eight steps of that
/// recurrence give h * 33^8 + (c0 * 33^7 + ... + c7), so each group of
/// eight bytes costs one dependent multiply-add instead of eight.
fn gnu_hash(bytes: &[u8]) -> u32 {
    let mut hash = 5381u32;
    let mut groups = bytes.chunks_exact(8);
    for group in &mut groups {
        let mut sum = 0u32;
        for (index, &byte) in group.iter().enumerate() {
            sum = sum.wrapping_add(u32::from(byte).wrapping_mul(POWERS[7 - index]));
        }
        hash = hash.wrapping_mul(POWERS[8]).wrapping_add(sum);
    }
    for &byte in groups.remainder() {
        hash = hash.wrapping_mul(33).wrapping_add(u32::from(byte));
    }
    hash
}

#[cfg(test)]
std::thread_local! {
    pub(crate) static HASH_COMPUTATIONS: core::cell::Cell<(usize, usize)> =
        const { core::cell::Cell::new((0, 0)) };
}

pub(crate) struct SymbolName<'a> {
    pub bytes: &'a [u8],
    gnu: OnceCell<u32>,
    sysv: OnceCell<u32>,
}

/// The length of the NUL-terminated name at the start of `tail` and its GNU
/// hash, from one pass: each eight-byte word is tested for a NUL byte, and a
/// word without one is folded into the hash as `gnu_hash` folds it. An
/// unterminated `tail` gives no result.
pub(crate) fn scan_name(tail: &[u8]) -> Option<(usize, u32)> {
    const ONES: u64 = 0x0101_0101_0101_0101;
    const HIGHS: u64 = 0x8080_8080_8080_8080;
    #[cfg(test)]
    HASH_COMPUTATIONS.with(|counts| {
        let (gnu, sysv) = counts.get();
        counts.set((gnu + 1, sysv));
    });
    let mut hash = 5381u32;
    let mut words = tail.chunks_exact(8);
    let mut length = 0;
    for word in &mut words {
        let value = u64::from_le_bytes(word.try_into().unwrap());
        // A high bit survives the mask when the word holds a NUL byte.
        if value.wrapping_sub(ONES) & !value & HIGHS != 0 {
            break;
        }
        let mut sum = 0u32;
        for (index, &byte) in word.iter().enumerate() {
            sum = sum.wrapping_add(u32::from(byte).wrapping_mul(POWERS[7 - index]));
        }
        hash = hash.wrapping_mul(POWERS[8]).wrapping_add(sum);
        length += 8;
    }
    for &byte in &tail[length..] {
        if byte == 0 {
            return Some((length, hash));
        }
        hash = hash.wrapping_mul(33).wrapping_add(u32::from(byte));
        length += 1;
    }
    None
}

impl<'a> SymbolName<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            gnu: OnceCell::new(),
            sysv: OnceCell::new(),
        }
    }

    /// A name with both hashes given, for checks that offer a table's
    /// candidates to a query with another name's hashes.
    #[cfg(test)]
    pub(crate) fn with_hashes(bytes: &'a [u8], gnu: u32, sysv: u32) -> Self {
        Self {
            bytes,
            gnu: OnceCell::from(gnu),
            sysv: OnceCell::from(sysv),
        }
    }

    /// A name whose GNU hash `scan_name` already computed.
    pub(crate) fn with_gnu(bytes: &'a [u8], gnu: u32) -> Self {
        Self {
            bytes,
            gnu: OnceCell::from(gnu),
            sysv: OnceCell::new(),
        }
    }

    pub(crate) fn gnu(&self) -> u32 {
        *self.gnu.get_or_init(|| {
            #[cfg(test)]
            HASH_COMPUTATIONS.with(|counts| {
                let (gnu, sysv) = counts.get();
                counts.set((gnu + 1, sysv));
            });
            count!(hashes += 1, hashed_bytes += self.bytes.len());
            gnu_hash(self.bytes)
        })
    }

    pub(crate) fn sysv(&self) -> u32 {
        *self.sysv.get_or_init(|| {
            #[cfg(test)]
            HASH_COMPUTATIONS.with(|counts| {
                let (gnu, sysv) = counts.get();
                counts.set((gnu, sysv + 1));
            });
            count!(hashes += 1, hashed_bytes += self.bytes.len());
            // gABI §8.5 folds the high nibble after incorporating each byte.
            let mut hash = 0u32;
            for &byte in self.bytes {
                hash = (hash << 4).wrapping_add(u32::from(byte));
                let high = hash & 0xf000_0000;
                hash = (hash ^ (high >> 24)) & !high;
            }
            hash
        })
    }
}
