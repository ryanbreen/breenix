//! The minimal fsync of a 4 KiB append, priced on the same device model and
//! clock as the rows: the data write, then once it completes one logical
//! journal record (one 4 KiB block: header, the inode's new size and the
//! extent, CRC-32C over the block) and one flush. The CPU work that
//! remains, building and checksumming the record, runs natively; the
//! syscall's entry and exit are the modeled constant.
use super::{costs, engine};
use serde_json::{json, Value};

const BLOCK: usize = 4096;

pub fn minimal_fsync(count: usize) -> Value {
    // A flush first, so the first sample's flush prices only its own writes.
    engine::device_calls(&[(engine::Kind::Flush, 0, 0)], || ());
    let before = engine::with(|engine| (engine.c.write_bytes, engine.c.write_calls, engine.c.flushes));
    let mut total = 0u64;
    let mut record = vec![0u8; BLOCK];
    for i in 0..count {
        let start = engine::fg_now();
        engine::charge(costs::SYSCALL_NS);
        let data_at = (1u64 << 30) + (i * BLOCK) as u64;
        engine::device_calls(&[(engine::Kind::Write, data_at, BLOCK as u64)], || ());
        engine::foreground(|| {
            // Header: magic, sequence, length; then inode, new size, extent.
            record[..8].copy_from_slice(b"BFSJRNL1");
            record[8..16].copy_from_slice(&(i as u64).to_le_bytes());
            record[16..24].copy_from_slice(&17u64.to_le_bytes());
            record[24..32].copy_from_slice(&(((i + 1) * BLOCK) as u64).to_le_bytes());
            record[32..40].copy_from_slice(&data_at.to_le_bytes());
            let crc = crate::breenfs::crc32c::checksum(std::hint::black_box(&record[..BLOCK - 4]));
            record[BLOCK - 4..].copy_from_slice(&crc.to_le_bytes());
        });
        let record_at = (2u64 << 30) + (i * BLOCK) as u64;
        engine::device_calls(&[(engine::Kind::Write, record_at, BLOCK as u64)], || ());
        engine::device_calls(&[(engine::Kind::Flush, 0, 0)], || ());
        total += engine::fg_now() - start;
    }
    let after = engine::with(|engine| (engine.c.write_bytes, engine.c.write_calls, engine.c.flushes));
    let per = |a: u64, b: u64| (a - b) as f64 / count as f64;
    json!({
        "ms_per_fsync": super::report::round(total as f64 / count as f64 / 1e6),
        "bytes_per_fsync": per(after.0, before.0),
        "write_calls_per_fsync": per(after.1, before.1),
        "flushes_per_fsync": per(after.2, before.2),
    })
}
