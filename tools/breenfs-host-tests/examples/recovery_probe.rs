//! DEV-251(1) timing probe: writable recovery of a large image. RIG_IMAGE
//! names the image; `writable` recovers it and opens its files view,
//! `capped` recovers it under the 2 s evaluation cap, and no argument
//! evaluates the selected cut read-only.
use breenfs_host_tests::{block::{BlockDevice, BlockError}, commit::DeviceStore, format::BLOCK_SIZE, ops::Files, recover, recovery_service as service};
use std::{fs::File, os::unix::fs::FileExt, time::Instant};

struct Image(File, u64);

impl BlockDevice for Image {
    fn read_block(&self, block: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        self.0.read_exact_at(buf, block * BLOCK_SIZE as u64).map_err(|_| BlockError::IoError)
    }
    fn write_block(&self, block: u64, buf: &[u8]) -> Result<(), BlockError> {
        self.0.write_all_at(buf, block * BLOCK_SIZE as u64).map_err(|_| BlockError::IoError)
    }
    fn flush(&self) -> Result<(), BlockError> {
        self.0.sync_all().map_err(|_| BlockError::IoError)
    }
    fn block_size(&self) -> usize {
        BLOCK_SIZE
    }
    fn num_blocks(&self) -> u64 {
        self.1
    }
}

fn open(writable: bool) -> Image {
    let path = std::env::var("RIG_IMAGE").unwrap();
    let file = std::fs::OpenOptions::new().read(true).write(writable).open(path).unwrap();
    let blocks = file.metadata().unwrap().len() / BLOCK_SIZE as u64;
    Image(file, blocks)
}

fn main() {
    let mode = std::env::args().nth(1).unwrap_or_default();
    let device = open(mode == "writable" || mode == "capped");
    if mode == "capped" {
        // The kernel's EVALUATION_CAP_NS, on the host's monotonic clock.
        let started = Instant::now();
        let polls = std::cell::Cell::new(0u64);
        let result = recover::recover_within(&device, true, &|| {
            polls.set(polls.get() + 1);
            started.elapsed().as_nanos() as u64 >= recover::EVALUATION_CAP_NS
        });
        println!("capped writable recovery elapsed={:?} polls={} result={:?}", started.elapsed(),
                 polls.get(), result.map(|sb| sb.generation));
        return;
    }
    if mode == "writable" {
        let started = Instant::now();
        let sb = recover::recover(&device, true).unwrap();
        let recovery = started.elapsed();
        let files = Files::new(DeviceStore(&device), &sb, 1, true).unwrap();
        println!("writable recovery elapsed={recovery:?} writable open elapsed={:?}", started.elapsed());
        println!("generation={} free={:?} floor={:?} orphans={}", sb.generation,
                 files.free_capacity(), files.single_root_floor(), files.has_orphans());
        return;
    }
    let sb = recover::recover(&device, false).unwrap();
    let files = Files::new(DeviceStore(&device), &sb, 1, false).unwrap();
    println!("selected generation={} free={:?} floor={:?} global_reserve={}", sb.generation,
             files.free_capacity(), files.single_root_floor(), sb.global_reserve);
    drop(files);
    let started = Instant::now();
    let result = service::evaluate(&device, &sb, &service::single_root_price);
    println!("production evaluation elapsed={:?}", started.elapsed());
    match result {
        Ok(certificate) => {
            println!("receipts={} work={:?} handoff generation={}", certificate.receipts().len(),
                     certificate.work(), certificate.handoff().generation);
            for receipt in certificate.receipts() {
                println!("  {:?} units {} -> {}", receipt.action, receipt.budget.before.free.units,
                         receipt.budget.after.free.units);
            }
        }
        Err(error) => println!("evaluation error={error:?}"),
    }
}
