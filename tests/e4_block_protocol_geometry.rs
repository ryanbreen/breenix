//! Run with rustc --edition=2021 --test tests/e4_block_protocol_geometry.rs.
#![allow(dead_code)]
#[path = "../kernel/src/drivers/ahci/geometry.rs"]
mod ata;
#[path = "../kernel/src/drivers/nvme/identify.rs"]
mod nvme;
#[path = "../kernel/src/drivers/virtio/blk_queue.rs"]
mod blk_queue;
#[path = "../kernel/src/sync/line.rs"]
mod line;
mod sync {
    pub(crate) use super::line;
}
#[path = "../kernel/src/drivers/virtio/blk_config.rs"]
mod virtio;
#[path = "../tools/virtio-blk-host-tests/src/device.rs"]
mod device;

#[test]
fn ata_uses_identify_logical_sectors_and_validity_bits() {
    let mut page = [0u8; 512];
    let word = |page: &mut [u8], index: usize, value: u16| {
        page[index * 2..index * 2 + 2].copy_from_slice(&value.to_le_bytes());
    };
    page[20..24].copy_from_slice(b"12AB");
    word(&mut page, 83, 0x6400); // Valid, LBA48 and FLUSH CACHE EXT.
    word(&mut page, 100, 128);
    word(&mut page, 106, 0x6003);
    let disk = ata::parse(&page).unwrap();
    assert_eq!((disk.sectors, disk.logical_bytes, disk.physical_bytes), (128, 512, 4096));
    word(&mut page, 106, 0x5000);
    word(&mut page, 117, 2048);
    let disk = ata::parse(&page).unwrap();
    assert_eq!((disk.sectors, disk.logical_bytes, disk.physical_bytes), (128, 4096, 4096));
    assert!(disk.matches_after_reset(ata::parse(&page).unwrap()));
    word(&mut page, 100, 129);
    assert!(!disk.matches_after_reset(ata::parse(&page).unwrap()));
    word(&mut page, 117, 768);
    assert!(ata::parse(&page).is_err());
    word(&mut page, 106, 0xffff); // Unreported: words 117–118 are unusable.
    assert_eq!(ata::parse(&page).unwrap().logical_bytes, 512);
    word(&mut page, 83, 0x2400);
    assert!(ata::parse(&page).is_err());
}

#[test]
fn nvme_active_format_rejects_metadata_protection_and_overflow() {
    let mut page = [0u8; 4096];
    page[..8].copy_from_slice(&512u64.to_le_bytes());
    page[25] = 16; // Seventeen formats, the active one is index 16.
    page[26] = 0x20;
    page[130] = 9;
    page[130 + 4 * 16] = 12;
    let disk = nvme::parse_namespace(&page).unwrap();
    assert_eq!((disk.sectors, disk.logical_bytes, disk.writes), (512, 4096, None));
    page[64] = 3; // Four blocks, and 256.
    page[72] = 255;
    assert_eq!(nvme::parse_namespace(&page).unwrap().writes, None);
    page[24] = 0x10;
    assert_eq!(nvme::parse_namespace(&page).unwrap().writes, Some((4, 256)));
    page[29] = 1;
    assert!(nvme::parse_namespace(&page).is_err());
    page[29] = 0;
    page[128 + 4 * 16] = 8;
    assert!(nvme::parse_namespace(&page).is_err());
    page[128 + 4 * 16] = 0;
    page[..8].copy_from_slice(&u64::MAX.to_le_bytes());
    assert!(nvme::parse_namespace(&page).is_err());
}

#[test]
fn virtio_reads_one_generation_and_serializes_wire_sectors_with_a_4k_hint() {
    use std::cell::Cell;
    use blk_queue::{request_type, BlkQueue, ChainStorage};

    let reads = Cell::new(0);
    let config = virtio::read_config(
        virtio::BLK_SIZE | virtio::SIZE_MAX | virtio::SEG_MAX | virtio::VERSION_1,
        || { let n = reads.get(); reads.set(n + 1); Some(n.min(1)) },
        |_| unreachable!(),
        |_| unreachable!(),
        |offset| match offset {
            0 => if reads.get() == 1 { 7 } else { 128 },
            4 => 0,
            8 => 4096,
            12 => 1,
            20 => 4096,
            _ => unreachable!(),
        },
    ).unwrap();
    assert_eq!((config.capacity, config.block_hint), (128, 4096));
    let block = virtio::block_bytes(config.block_hint).unwrap();
    assert_eq!(virtio::chain_blocks(3 * 4096 + 512, block), Ok(3 * 4096));
    assert!(virtio::chain_blocks(2048, block).is_err());
    assert_eq!(virtio::transfer_end(120, 4096, block, 128), Ok(128));
    for (sector, len) in [(120, 512), (121, 4096), (124, 4096), (128, 4096), (0, 0)] {
        assert!(virtio::transfer_end(sector, len, block, 128).is_err(), "{len} bytes at {sector}");
    }
    assert!([0, 256, 768, 8192].iter().all(|&bytes| virtio::block_bytes(bytes).is_err()));
    assert_eq!(reads.get(), 4);
    let mem = device::shared(8);
    let mut dev = device::Device::new(&mem, config.capacity as usize);
    let mut dma = device::Dma(mem.clone());
    let mut chain = ChainStorage::EMPTY;
    chain.header = 0x1000;
    chain.status = 0x2000;
    chain.frames[0] = 0x3000;
    chain.frame_count = 1;
    let mut queue = BlkQueue::new(device::Ring(mem), 8, config.limits, &[chain]).unwrap();
    let slot = queue.reserve(1).unwrap();
    queue.submit(&mut dma, slot, request_type::IN, 120, None, 4096).unwrap();
    assert!(queue.publish());
    let request = dev.take().pop().unwrap();
    assert_eq!((request.sector, request.data[0].len), (120, 4096));
}

/// The loader of the BXTEST disk asks for single sectors.
#[test]
fn virtio_reads_single_sectors_of_larger_blocks() {
    let disk: Vec<u8> = (0..64 * 512).map(|at| (at / 7) as u8).collect();
    for block in [512, 1024, 4096] {
        let read = |sector: u64| {
            let mut buffer = [0; 512];
            virtio::read_sector(sector, block, &mut buffer, |start, bytes| {
                virtio::transfer_end(start, bytes.len(), block, 64)?;
                bytes.copy_from_slice(&disk[start as usize * 512..][..bytes.len()]);
                Ok(())
            }).map(|()| buffer)
        };
        for sector in 0..64 {
            assert!(read(sector).unwrap() == disk[sector as usize * 512..][..512], "{block}: sector {sector}");
        }
        assert_eq!(read(64), Err("Sector out of range"));
    }
}

#[test]
fn virtio_rejects_bad_capacity_and_hints() {
    use virtio::{BLK_SIZE, TOPOLOGY};
    for (capacity, hint, physical_exp, offset) in [
        (0, 512, 0, 0), (u64::MAX, 512, 0, 0), (128, 768, 0, 0), (128, 512, 3, 8),
    ] {
        assert!(virtio::read_config(
            BLK_SIZE | TOPOLOGY,
            || None,
            |at| if at == 24 { physical_exp } else { offset },
            |_| 0,
            |at| match at {
                0 => capacity as u32,
                4 => (capacity >> 32) as u32,
                20 => hint,
                28 => 0,
                _ => unreachable!(),
            },
        ).is_err());
    }
}
