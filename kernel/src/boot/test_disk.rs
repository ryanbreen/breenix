//! BXTEST format disk loader
//!
//! Reads userspace binaries from a test disk in BXTEST format.
//!
//! See the shared BXTEST layout in [super::bxtest].

pub use super::bxtest::{BinaryEntry, TestDiskHeader};
use super::bxtest::{ENTRY_SIZE, SECTOR_SIZE};
use alloc::vec::Vec;

/// Test disk reader
pub struct TestDisk {
    pub header: TestDiskHeader,
    pub entries: Vec<BinaryEntry>,
}

impl TestDisk {
    /// Read and parse a test disk from the VirtIO block device
    pub fn read() -> Result<Self, &'static str> {
        use crate::drivers::virtio::block_mmio::read_sector;

        crate::serial_println!("[test_disk] Reading BXTEST disk...");

        // Read sector 0 (header)
        let mut sector0 = [0u8; SECTOR_SIZE];
        read_sector(0, 0, &mut sector0)?;

        let header = TestDiskHeader::parse(&sector0)?;

        crate::serial_println!(
            "[test_disk] Found BXTEST disk: version={}, {} binaries",
            header.version,
            header.binary_count
        );

        let mut entries = Vec::with_capacity(header.binary_count as usize);
        for sector_idx in 0..header.table_sectors() {
            let mut sector_data = [0u8; SECTOR_SIZE];
            read_sector(0, 1 + sector_idx as u64, &mut sector_data)?;

            for bytes in sector_data.chunks_exact(ENTRY_SIZE) {
                if entries.len() == header.binary_count as usize {
                    break;
                }
                let entry = BinaryEntry::parse(bytes.try_into().unwrap())?;

                crate::serial_println!(
                    "[test_disk]   [{}] '{}' at sector {}, {} bytes",
                    entries.len(),
                    entry.name_str(),
                    entry.sector_offset,
                    entry.size_bytes
                );

                entries.push(entry);
            }
        }

        Ok(TestDisk { header, entries })
    }

    /// Find a binary by name
    pub fn find_binary(&self, name: &str) -> Option<&BinaryEntry> {
        self.entries.iter().find(|e| e.name_str() == name)
    }

    /// Read a binary's data from the disk
    pub fn read_binary(&self, entry: &BinaryEntry) -> Result<Vec<u8>, &'static str> {
        use crate::drivers::virtio::block_mmio::read_sector;

        let size = entry.size_bytes as usize;
        let sectors_needed = (size + SECTOR_SIZE - 1) / SECTOR_SIZE;

        crate::serial_println!(
            "[test_disk] Reading binary '{}': {} bytes ({} sectors) from sector {}",
            entry.name_str(),
            size,
            sectors_needed,
            entry.sector_offset
        );

        let mut data = Vec::with_capacity(sectors_needed * SECTOR_SIZE);

        for i in 0..sectors_needed {
            // Progress indicator every 32 sectors
            if i % 32 == 0 {
                crate::serial_println!("[test_disk]   Reading sector {}/{}", i, sectors_needed);
            }
            let mut sector = [0u8; SECTOR_SIZE];
            read_sector(0, entry.sector_offset + i as u64, &mut sector)?;
            data.extend_from_slice(&sector);
        }

        // Truncate to actual size
        data.truncate(size);

        crate::serial_println!(
            "[test_disk] Read {} bytes for '{}'",
            data.len(),
            entry.name_str()
        );

        Ok(data)
    }

    /// List all binary names
    pub fn list_binaries(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|e| e.name_str())
    }
}

/// Load a userspace binary from the test disk and start it through the
/// scheduler. The caller is the `init-loader` kernel thread (design §6), so
/// the process runs when a CPU dispatches it, as every user thread does.
/// On failure, returns an error string.
#[cfg(target_arch = "aarch64")]
pub fn run_userspace_from_disk(binary_name: &str) -> Result<(), &'static str> {
    use alloc::boxed::Box;
    use alloc::string::String;

    crate::serial_println!();
    crate::serial_println!("========================================");
    crate::serial_println!("  Loading userspace: {}", binary_name);
    crate::serial_println!("========================================");

    // Read the test disk
    let disk = TestDisk::read()?;

    // Find the requested binary
    let entry = disk
        .find_binary(binary_name)
        .ok_or("Binary not found on disk")?;

    // Read the binary data
    let elf_data = disk.read_binary(entry)?;

    // Verify it's an ELF file
    if elf_data.len() < 4 || &elf_data[0..4] != b"\x7fELF" {
        return Err("Not a valid ELF file");
    }

    crate::serial_println!("[boot] Creating process via process manager...");

    // Set up argv with the program name as argv[0]
    let argv: [&[u8]; 1] = [binary_name.as_bytes()];

    // Create a process using the process manager - this properly registers
    // the process and thread so fork() can find them
    // The row's exit's room, reserved outside PROCESS_MANAGER (E1-13c).
    let reclaim_room = crate::task::process_task::reserve_process_reclaim();
    let pid = {
        let mut manager_guard = crate::process::manager();
        if let Some(ref mut manager) = *manager_guard {
            let root = crate::process::credentials::ProcessCredentials::root();
            let room = reclaim_room.map_err(|_| "reclaim room refused")?;
            manager.create_process_with_argv(String::from(binary_name), &elf_data, &argv, &root, None, room)?
        } else {
            return Err("Process manager not initialized");
        }
    };

    crate::serial_println!("[boot] Created process with PID {}", pid.as_u64());

    // Get the process entry point and thread info
    let (entry_point, thread_id, user_sp) = {
        let manager_guard = crate::process::manager();
        if let Some(ref manager) = *manager_guard {
            if let Some(process) = manager.get_process(pid) {
                let entry = process.entry_point.as_u64();
                let thread = process
                    .main_thread
                    .as_ref()
                    .ok_or("Process has no main thread")?;
                let tid = thread.id;
                // Get the SP from the thread's context (points to argc on the stack)
                let sp = thread.context.sp_el0;
                (entry, tid, sp)
            } else {
                return Err("Process not found after creation");
            }
        } else {
            return Err("Process manager not available");
        }
    };

    crate::serial_println!(
        "[boot] Process ready: entry={:#x}, thread={}, sp={:#x}",
        entry_point,
        thread_id,
        user_sp
    );

    // Register the thread with the scheduler so fork() can find it
    let scheduler_thread = {
        let mut manager_guard = crate::process::manager();
        if let Some(ref mut manager) = *manager_guard {
            if let Some(process) = manager.get_process_mut(pid) {
                if let Some(thread) = &mut process.main_thread {
                    crate::serial_println!("[boot] Spawning thread {} to scheduler", thread.id);
                    let thread_id = thread.id;
                    Some((Box::new(thread.publish_to_scheduler()), thread_id))
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        }
    };
    let (thread, thread_id) = scheduler_thread.ok_or("Process has no thread to schedule")?;
    crate::task::scheduler::spawn(thread);
    crate::serial_println!("[boot] {} started through the scheduler (thread {})", binary_name, thread_id);
    Ok(())
}

/// Stub for x86_64 - the real implementation uses different infrastructure
#[cfg(target_arch = "x86_64")]
pub fn run_userspace_from_disk(_binary_name: &str) -> Result<(), &'static str> {
    Err("Use x86_64-specific boot infrastructure")
}
