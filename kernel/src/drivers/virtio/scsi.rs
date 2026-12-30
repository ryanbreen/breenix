//! The disks of a virtio SCSI host on the PCI bus (virtio 1.2, section 5.6).
//!
//! The host carries SCSI commands to targets, each with logical units. This
//! finds the units that are disks at start, and gives each to the block driver
//! (`block::VirtioBlockDevice`), which reads, writes, and flushes them through
//! the host's one request queue. A disk that is attached to a running machine is
//! not noticed: the features that report one are not asked for.

use super::blk_config;
use super::block::{self, monotonic_now_ns, Channel, VirtioBlockDevice, SECTOR_SIZE};
use super::blk_queue::{Limits, MAX_CHAINS, MAX_SEGMENTS, FRAME_BYTES};
use super::pci_x86::{Transport, VERSION_1};
use super::scsi_command::{self, Command, Disk, Unit, Verdict};
use crate::drivers::pci::Device as PciDevice;
use alloc::sync::Arc;
use alloc::vec::Vec;

/// The queues: task management, events, and requests from 2 on (5.6.2).
const CONTROL_QUEUE: u16 = 0;
const EVENT_QUEUE: u16 = 1;
const REQUEST_QUEUE: u16 = 2;

/// Offsets in the device configuration (5.6.4).
mod config {
    pub const SEG_MAX: u16 = 4;
    pub const MAX_SECTORS: u16 = 8;
    pub const CMD_PER_LUN: u16 = 12;
    pub const SENSE_SIZE: u16 = 20;
    pub const CDB_SIZE: u16 = 24;
    pub const MAX_TARGET: u16 = 30;
    pub const BYTES: usize = 36;
}

/// How long a disk may take to become ready at start.
const READY_LIMIT_NS: u64 = 30_000_000_000;
/// How often a command is given again at start: a disk reports each thing that
/// happened to it since the last reset once, instead of doing the command.
const MAX_AGAIN: u32 = 16;

/// Find the disks of every virtio SCSI host.
pub fn init() {
    let hosts = match crate::drivers::pci::find_virtio_scsi_devices() {
        Ok(hosts) => hosts,
        Err(error) => {
            log::error!("VirtIO SCSI: {}", error);
            return;
        }
    };
    for pci in &hosts {
        log::info!("VirtIO SCSI: host at {:02x}:{:02x}.{}", pci.bus, pci.device, pci.function);
        match start(pci) {
            Ok(disks) => {
                pci.claim("virtio-scsi");
                crate::drivers::device_class::storage_initialized("virtio-scsi", disks);
            }
            Err(error) => log::error!("VirtIO SCSI: {}", error),
        }
    }
}

/// Start the host of `pci`, and give its disks to the block driver.
fn start(pci: &PciDevice) -> Result<usize, &'static str> {
    let (mut device, features, interrupt) = Transport::open(pci, 0, block::message_interrupt, "virtio-scsi")?;
    if device.config_bytes() < config::BYTES {
        return Err("the configuration is incomplete");
    }
    // A reset sets both sizes, and this driver leaves them (5.6.4).
    if device.read_config_u32(config::SENSE_SIZE) as usize != scsi_command::SENSE_BYTES
        || device.read_config_u32(config::CDB_SIZE) as usize != scsi_command::COMMAND_BYTES
    {
        return Err("the sizes of a command and of its sense data are not those after a reset");
    }
    let sectors = device.read_config_u32(config::MAX_SECTORS) as usize;
    let depth = device.read_config_u32(config::CMD_PER_LUN) as usize;
    let last_target = device.read_config_u16(config::MAX_TARGET).min(u8::MAX.into()) as u8;
    let limits = Limits {
        seg_max: device.read_config_u32(config::SEG_MAX),
        size_max: 0,
        exact_used_len: features & VERSION_1 != 0,
    };
    // Whole frames within the most that one command may move, where the device
    // says that; and no more commands at once than a disk takes.
    let frames = if sectors == 0 { MAX_SEGMENTS } else { (sectors * SECTOR_SIZE / FRAME_BYTES).max(1) };
    let chains = if depth == 0 { MAX_CHAINS } else { depth };

    // The first two queues have to exist, and stay empty: no command is
    // aborted, and no event is asked for.
    device.setup_queue(CONTROL_QUEUE, interrupt, false)?;
    device.setup_queue(EVENT_QUEUE, interrupt, false)?;
    let queue = device.setup_queue(REQUEST_QUEUE, interrupt, true)?;
    let channel = Channel::new(device, interrupt, REQUEST_QUEUE, queue, limits, chains, frames)?;
    channel.start();

    let found = find_disks(&channel, last_target).and_then(|disks| {
        let count = disks.len();
        if count > 0 {
            block::publish(disks)?;
        }
        Ok(count)
    });
    if !matches!(found, Ok(count) if count > 0) {
        channel.abandon();
    }
    found
}

/// Give `unit` a command that answers with data, or none for an empty `data`,
/// until it was carried out or failed.
fn ask(channel: &Channel, unit: Unit, command: Command, data: &mut [u8]) -> Result<Verdict, &'static str> {
    let started = monotonic_now_ns();
    let mut again = 0;
    loop {
        match channel.poll_command(&scsi_command::request(unit, 0, &command), data)? {
            Verdict::Again if again < MAX_AGAIN => again += 1,
            Verdict::Later if monotonic_now_ns().saturating_sub(started) < READY_LIMIT_NS => {
                let from = monotonic_now_ns();
                while monotonic_now_ns().saturating_sub(from) < 1_000_000 {
                    core::hint::spin_loop();
                }
            }
            Verdict::Again | Verdict::Later => return Ok(Verdict::Failed("the disk does not become ready")),
            verdict => return Ok(verdict),
        }
    }
}

fn find_disks(channel: &Arc<Channel>, last_target: u8) -> Result<Vec<Arc<VirtioBlockDevice>>, &'static str> {
    let mut disks = Vec::new();
    for target in 0..=last_target {
        // Unit 0 answers for its target, whether or not it is a disk.
        let mut inquiry = [0; 36];
        let first = Unit { target, lun: 0 };
        if ask(channel, first, Command::inquiry(36), &mut inquiry)? != Verdict::Good {
            continue;
        }
        let mut list = [0; 8 + 8 * 64];
        let bytes = list.len() as u32;
        if ask(channel, first, Command::report_luns(bytes), &mut list)? != Verdict::Good {
            // A list of unit 0 alone.
            list = [0; 8 + 8 * 64];
            list[3] = 8;
        }
        for lun in scsi_command::reported_luns(&list) {
            let unit = Unit { target, lun };
            match attach(channel, unit) {
                Ok(Some(disk)) => {
                    disks.try_reserve(1).map_err(|_| "no memory for the list of disks")?;
                    disks.push(disk);
                }
                Ok(None) => {}
                Err(error) => log::error!("VirtIO SCSI: target {} unit {}: {}", target, lun, error),
            }
        }
    }
    Ok(disks)
}

/// The disk at `unit`, if that is one.
fn attach(channel: &Arc<Channel>, unit: Unit) -> Result<Option<Arc<VirtioBlockDevice>>, &'static str> {
    let good = |verdict| match verdict {
        Verdict::Good => Ok(()),
        Verdict::Failed(reason) => Err(reason),
        _ => Err("the disk refused a command that every disk has"),
    };
    let mut inquiry = [0; 36];
    good(ask(channel, unit, Command::inquiry(36), &mut inquiry)?)?;
    if !scsi_command::is_disk(&inquiry) {
        return Ok(None);
    }
    good(ask(channel, unit, Command::test_unit_ready(), &mut [])?)?;

    let mut short = [0; 8];
    good(ask(channel, unit, Command::read_capacity_10(), &mut short)?)?;
    let (mut blocks, mut block_bytes) = scsi_command::capacity_10(&short);
    if blocks.is_none() {
        let mut long = [0; 32];
        good(ask(channel, unit, Command::read_capacity_16(32), &mut long)?)?;
        (blocks, block_bytes) = scsi_command::capacity_16(&long);
    }
    let blocks = blocks.ok_or("the disk gives no size")?;
    let block_bytes = blk_config::block_bytes(block_bytes)?;
    let sectors = blocks.checked_mul((block_bytes / SECTOR_SIZE) as u64).ok_or("the disk gives an impossible size")?;

    let mut mode = [0; 64];
    let (protected, cache) = match ask(channel, unit, Command::mode_sense_caching(64), &mut mode)? {
        Verdict::Good => scsi_command::caching(&mode),
        _ => (false, None),
    };
    // Whether the disk can be told to empty its write cache is found out here,
    // where nothing has been written.
    let flushes = ask(channel, unit, Command::synchronize_cache(), &mut [])? == Verdict::Good;
    let read_only = protected || (!flushes && cache != Some(false));
    if read_only && !protected {
        log::error!("VirtIO SCSI: the disk may cache writes and takes no flush: it is read-only");
    }
    let names = scsi_command::names(&inquiry);
    log::info!(
        "VirtIO SCSI: target {} unit {}: {}, {} blocks of {} bytes, write cache {}, {}",
        unit.target,
        unit.lun,
        core::str::from_utf8(&names).unwrap_or("?").trim_end(),
        blocks,
        block_bytes,
        match cache { Some(true) => "on", Some(false) => "off", None => "unknown" },
        if read_only { "read-only" } else { "writable" }
    );
    let disk = Disk::new(unit, cache != Some(false), block_bytes).ok_or("no memory for a disk")?;
    let mut device = VirtioBlockDevice::over(channel.clone(), Some(disk), sectors, block_bytes, flushes, read_only)?;
    device.set_names(crate::block::topology::Names::new(&names[..8], &names[8..]));
    Arc::try_new(device).map(Some).map_err(|_| "no memory for a disk")
}
