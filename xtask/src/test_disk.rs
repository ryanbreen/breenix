//! Test Disk Image Builder
//!
//! Creates a raw disk image containing userspace test binaries in a simple custom format.
//!
//! BXTEST v2 reserves sector 0 for the header and sectors 1–128 for
//! 1,024 entries. Sector-aligned payloads begin at sector 129.
//!
//! ## Usage
//!
//! ```bash
//! cargo run -p xtask -- create-test-disk
//! ```
//!
//! Reads compiled ELF binaries from `userspace/programs/*.elf` and creates
//! `target/test_binaries.img`.

use anyhow::{bail, Result};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;

use crate::bxtest::{
    BinaryEntry, TestDiskHeader, DATA_START_SECTOR, ENTRY_SIZE, MAGIC, MAX_BINARIES, SECTOR_SIZE,
    TABLE_SECTORS, VERSION,
};

impl TestDiskHeader {
    fn as_bytes(&self) -> [u8; SECTOR_SIZE] {
        let mut bytes = [0u8; SECTOR_SIZE];
        bytes[..8].copy_from_slice(MAGIC);
        bytes[8..12].copy_from_slice(&self.version.to_le_bytes());
        bytes[12..16].copy_from_slice(&self.binary_count.to_le_bytes());
        bytes
    }
}

impl BinaryEntry {
    fn new(name: &str, sector_offset: u64, size_bytes: u64) -> Self {
        let mut name_bytes = [0u8; 32];
        let name_len = name.len().min(31); // Leave room for null terminator
        name_bytes[..name_len].copy_from_slice(&name.as_bytes()[..name_len]);

        Self {
            name: name_bytes,
            sector_offset,
            size_bytes,
        }
    }

    fn as_bytes(&self) -> [u8; ENTRY_SIZE] {
        let mut bytes = [0u8; ENTRY_SIZE];
        bytes[0..32].copy_from_slice(&self.name);
        bytes[32..40].copy_from_slice(&self.sector_offset.to_le_bytes());
        bytes[40..48].copy_from_slice(&self.size_bytes.to_le_bytes());
        bytes
    }
}

pub fn create_test_disk() -> Result<()> {
    write_test_disk(
        Path::new("userspace/programs"),
        Path::new("target/test_binaries.img"),
    )
}

/// The x86-64 test disk from the ELFs installed in `userspace_dir`.
fn write_test_disk(userspace_dir: &Path, output_path: &Path) -> Result<()> {
    println!("Creating test disk image...");

    // Find all .elf files from userspace/programs/
    let mut binaries = Vec::new();

    if !userspace_dir.exists() {
        bail!(
            "Userspace tests directory not found: {}",
            userspace_dir.display()
        );
    }

    for entry in fs::read_dir(userspace_dir)? {
        let entry = entry?;
        let path = entry.path();

        if path.extension().and_then(|s| s.to_str()) == Some("elf") {
            if let Some(name) = path.file_stem().and_then(|s| s.to_str()) {
                let mut file = File::open(&path)?;
                let mut data = Vec::new();
                file.read_to_end(&mut data)?;

                binaries.push((name.to_string(), data));
            }
        }
    }

    // The testing kernel loads the Rust std test by its crate name, hello_std_real
    // (kernel/src/test_exec.rs). build.sh installs that crate's binary as
    // hello_world.elf, byte for byte, so it is taken from the install list: Cargo's
    // target directory need not be visible here (a metal build binds its own only
    // while build.sh runs).
    match binaries.iter().find(|(name, _)| name == "hello_world") {
        Some((_, data)) if data.starts_with(b"\x7fELF") => {
            println!("  Including std test: hello_std_real ({} bytes, as hello_world.elf)", data.len());
            let data = data.clone();
            binaries.push(("hello_std_real".to_string(), data));
        }
        _ => bail!(
            "{}/hello_world.elf (hello_std_real) is not an installed ELF; run userspace/programs/build.sh",
            userspace_dir.display()
        ),
    }

    write_image(binaries, output_path)
}

fn write_image(mut binaries: Vec<(String, Vec<u8>)>, output_path: &Path) -> Result<()> {
    if binaries.len() > MAX_BINARIES {
        bail!(
            "Too many binaries: {} (max: {})",
            binaries.len(),
            MAX_BINARIES
        );
    }

    // Sort binaries by name for deterministic output
    binaries.sort_by(|a, b| a.0.cmp(&b.0));

    println!("  Found {} test binaries", binaries.len());

    // Create output file
    let mut output = File::create(output_path)?;

    let header = TestDiskHeader {
        version: VERSION,
        binary_count: binaries.len() as u32,
    };
    output.write_all(&header.as_bytes())?;

    // Write the entire reserved table, including unused slots on a partial disk.
    let mut table = vec![0; TABLE_SECTORS * SECTOR_SIZE];
    let mut current_sector = DATA_START_SECTOR;
    for (slot, (name, data)) in table.chunks_exact_mut(ENTRY_SIZE).zip(&binaries) {
        let entry = BinaryEntry::new(name, current_sector, data.len() as u64);
        slot.copy_from_slice(&entry.as_bytes());
        let sectors = data.len().div_ceil(SECTOR_SIZE) as u64;
        println!(
            "  Added: {} ({} bytes, sector {})",
            name,
            data.len(),
            current_sector
        );
        current_sector += sectors;
    }
    output.write_all(&table)?;

    let mut total_bytes = 0u64;
    for (_, data) in &binaries {
        let size_bytes = data.len();
        total_bytes += size_bytes as u64;
        // Write data
        output.write_all(data)?;

        // Pad to sector boundary
        let remainder = size_bytes % SECTOR_SIZE;
        if remainder != 0 {
            let padding = vec![0u8; SECTOR_SIZE - remainder];
            output.write_all(&padding)?;
        }
    }

    let total_sectors = current_sector;
    let total_mb = (total_sectors * SECTOR_SIZE as u64) as f64 / (1024.0 * 1024.0);

    println!("\nTest disk created: {}", output_path.display());
    println!("  Binaries: {}", binaries.len());
    println!(
        "  Data size: {} bytes ({:.2} MB)",
        total_bytes,
        total_bytes as f64 / (1024.0 * 1024.0)
    );
    println!(
        "  Disk size: {} sectors ({:.2} MB)",
        total_sectors, total_mb
    );

    Ok(())
}

pub fn create_test_disk_aarch64() -> Result<()> {
    println!("Creating ARM64 test disk image...");

    let userspace_dir = Path::new("userspace/programs/aarch64");
    let output_path = Path::new("target/aarch64_test_binaries.img");

    // Find all .elf files
    let mut binaries = Vec::new();

    if !userspace_dir.exists() {
        bail!("ARM64 userspace directory not found: {}\nRun: cd userspace/programs && ./build-aarch64.sh", userspace_dir.display());
    }

    for entry in fs::read_dir(userspace_dir)? {
        let entry = entry?;
        let path = entry.path();

        if path.extension().and_then(|s| s.to_str()) == Some("elf") {
            if let Some(name) = path.file_stem().and_then(|s| s.to_str()) {
                let mut file = File::open(&path)?;
                let mut data = Vec::new();
                file.read_to_end(&mut data)?;

                // Verify it's an ARM64 ELF
                if data.len() >= 18 && &data[0..4] == b"\x7fELF" && data[18] == 0xB7 {
                    binaries.push((name.to_string(), data));
                } else {
                    println!("  Warning: {} is not an ARM64 ELF, skipping", name);
                }
            }
        }
    }

    if binaries.is_empty() {
        bail!("No ARM64 .elf files found in {}", userspace_dir.display());
    }

    write_image(binaries, output_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_table_round_trip() {
        let directory = std::env::temp_dir().join(format!("bxtest-full-{}", std::process::id()));
        fs::create_dir(&directory).unwrap();
        let output = directory.join("disk.img");
        let mut expected = Vec::new();
        for i in 0..1022 {
            let name = format!("bin{i:04}");
            let data = format!("\x7fELF{name}").repeat(1 + i % 60).into_bytes();
            fs::write(directory.join(format!("{name}.elf")), &data).unwrap();
            expected.push((name, data));
        }
        fs::write(directory.join("hello_world.elf"), b"\x7fELFstd").unwrap();
        expected.push(("hello_std_real".into(), b"\x7fELFstd".to_vec()));
        expected.push(("hello_world".into(), b"\x7fELFstd".to_vec()));

        let result = write_test_disk(&directory, &output).and_then(|_| Ok(fs::read(&output)?));
        fs::remove_dir_all(&directory).unwrap();
        let image = result.unwrap();
        let header = TestDiskHeader::parse(image[..SECTOR_SIZE].try_into().unwrap()).unwrap();
        assert_eq!(header.binary_count, 1024);
        assert_eq!(header.table_sectors(), 128);
        let start = (1 + header.table_sectors()) * SECTOR_SIZE;
        let table = &image[SECTOR_SIZE..start];
        let mut offset = start;
        for (bytes, (name, data)) in table.chunks_exact(ENTRY_SIZE).zip(expected) {
            let entry = BinaryEntry::parse(bytes.try_into().unwrap()).unwrap();
            assert_eq!(entry.name_str(), name);
            assert_eq!(entry.sector_offset as usize * SECTOR_SIZE, offset);
            assert_eq!(entry.size_bytes as usize, data.len());
            assert_eq!(&image[offset..offset + data.len()], data);
            offset += data.len().div_ceil(SECTOR_SIZE) * SECTOR_SIZE;
        }
        assert_eq!(offset, image.len());

        let mut old_header: [u8; SECTOR_SIZE] = image[..SECTOR_SIZE].try_into().unwrap();
        old_header[8..12].copy_from_slice(&1u32.to_le_bytes());
        assert!(TestDiskHeader::parse(&old_header)
            .unwrap_err()
            .contains("version"));
    }

    fn entries(image: &[u8]) -> Vec<(String, Vec<u8>)> {
        let count = u32::from_le_bytes(image[12..16].try_into().unwrap()) as usize;
        (0..count)
            .map(|index| {
                let entry = &image[SECTOR_SIZE + index * 64..SECTOR_SIZE + index * 64 + 64];
                let name = String::from_utf8(entry[..32].iter().copied().take_while(|&b| b != 0).collect()).unwrap();
                let offset = u64::from_le_bytes(entry[32..40].try_into().unwrap()) as usize * SECTOR_SIZE;
                let size = u64::from_le_bytes(entry[40..48].try_into().unwrap()) as usize;
                (name, image[offset..offset + size].to_vec())
            })
            .collect()
    }

    #[test]
    fn hello_std_real_comes_from_the_installed_hello_world_elf() {
        let directory = std::env::temp_dir().join(format!("breenix-test-disk-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        let output = directory.join("test_binaries.img");
        fs::write(directory.join("fork_test.elf"), b"\x7fELFfork").unwrap();
        // No hello_world.elf: the disk would lack a binary the testing kernel loads.
        assert!(write_test_disk(&directory, &output).is_err());
        fs::write(directory.join("hello_world.elf"), b"\x7fELFstd").unwrap();
        write_test_disk(&directory, &output).unwrap();
        let found = entries(&fs::read(&output).unwrap());
        fs::remove_dir_all(&directory).unwrap();
        let named = |name: &str| found.iter().find(|(entry, _)| entry == name).map(|(_, data)| data.clone());
        assert_eq!(named("hello_std_real").as_deref(), Some(&b"\x7fELFstd"[..]));
        assert_eq!(named("hello_world").as_deref(), Some(&b"\x7fELFstd"[..]));
        assert_eq!(named("fork_test").as_deref(), Some(&b"\x7fELFfork"[..]));
    }
}
