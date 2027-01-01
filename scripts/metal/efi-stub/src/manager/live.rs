//! The installed manager reads the staged payload from the BreenFS system
//! partition. Only the firmware writes the ESP, including its attempt record.
use core::ptr::{null, null_mut};

use metal_efi::breenfs_files::{self, Reader, BLOCK, NODE};
use metal_efi::files::{self, Root};
use metal_efi::live_flash::Manifest;
use metal_efi::live_sequence::{self, Media, Outcome};
use metal_efi::say;
use metal_efi::slot_store::{Esp, ImagePages};
use metal_efi::slot_transaction::Records;
use metal_efi::uefi::*;

use crate::slots;

const CONFIG: &str = "\\EFI\\BREENIX\\LIVE.CFG";

#[repr(align(4096))]
struct Aligned<const N: usize>([u8; N]);

unsafe fn system_disk(boot: &BootServices, root: &Root) -> Result<*mut BlockIo, Status> {
    let mut signature = [0; 17];
    if root.size(CONFIG)? != 16 || root.read(CONFIG, &mut signature)? != 16 {
        return Err(VOLUME_CORRUPTED);
    }
    let signature: [u8; 16] = signature[..16].try_into().unwrap();
    let mut count = 0;
    let mut handles = null_mut();
    ok((boot.locate_handle_buffer)(
        BY_PROTOCOL,
        &BLOCK_IO,
        null(),
        &mut count,
        &mut handles,
    ))?;
    let mut found = None;
    let mut duplicate = false;
    for &handle in core::slice::from_raw_parts(handles, count) {
        if partition_signature(boot, handle) == Some(signature) {
            if found.replace(handle).is_some() {
                duplicate = true;
            }
        }
    }
    (boot.free_pool)(handles.cast());
    if duplicate {
        return Err(VOLUME_CORRUPTED);
    }
    files::block_io(boot, found.ok_or(NOT_FOUND)?)
}

/// Say which flash is CURRENT. It needs no system partition.
pub unsafe fn settle(boot: &BootServices, image: Handle, root: &Root, records: &mut Records) {
    let settled = files::own_device(boot, image).and_then(|device| {
        let esp = Esp::new(root, boot, device);
        let settled = live_sequence::settle(&esp, records)?;
        slots::collect(&esp, records);
        Ok(settled)
    });
    match settled {
        Ok(Some(m)) => promoted(&m),
        Ok(None) => {}
        Err(status) => say!("live flash refused ({:#x})", status),
    }
}

fn promoted(m: &Manifest) {
    say!("live flash: promoted {} {}", ascii(&m.token), ascii(&m.commit));
}

/// Start a staged kernel that was not started yet. Returns only when there is none to start.
pub unsafe fn start(
    boot: &BootServices,
    runtime: &RuntimeServices,
    image: Handle,
    root: &Root,
    records: &mut Records,
) {
    match take(boot, image, root, records) {
        Ok(Some(mut new)) => {
            (boot.set_watchdog_timer)(300, 0, 0, null());
            let status = new.mount(boot).map_or_else(
                |status| status,
                |volume| metal_efi::bootdisk::start_bootloader(boot, image, volume, "kernel slot"),
            );
            say!("live flash: candidate returned ({:#x}); restarting", status);
            (runtime.reset_system)(RESET_COLD, SUCCESS, 0, null());
        }
        Ok(None) => {}
        Err(status) => say!("live flash refused ({:#x}); booting CURRENT", status),
    }
}

unsafe fn take<'boot>(
    boot: &'boot BootServices,
    image: Handle,
    root: &Root,
    records: &mut Records,
) -> Result<Option<StagedImage<'boot>>, Status> {
    let io = match system_disk(boot, root) {
        Ok(io) => io,
        Err(NOT_FOUND) => return Ok(None),
        Err(status) => return Err(status),
    };
    let media = &*(*io).media;
    let sector = u64::from(media.block_size);
    if media.logical_partition == 0
        || media.media_present == 0
        || sector == 0
        || BLOCK as u64 % sector != 0
        || media.io_align > BLOCK as u32
    {
        return Err(UNSUPPORTED);
    }
    let ratio = BLOCK as u64 / sector;
    let total = media.last_block.checked_add(1).ok_or(VOLUME_CORRUPTED)? / ratio;
    let mut scratch = Aligned([0; NODE]);
    let mut read = |block: u64, output: &mut [u8]| {
        ok(((*io).read_blocks)(
            io,
            media.media_id,
            block * ratio,
            output.len(),
            output.as_mut_ptr().cast(),
        ))
        .map_err(|_| ())
    };
    let refused = |error: breenfs_files::Error| {
        say!("live flash: system BreenFS refused ({})", error.name());
        VOLUME_CORRUPTED
    };
    // BreenFS v2: the reader applies the journal's committed entries, so an
    // acknowledged fsync of a staged file is read even before a checkpoint.
    let bytes = Reader::journal_bytes(total, &mut scratch.0, &mut read).map_err(refused)?;
    let mut journal = if bytes == 0 { None } else { Some(ImagePages::allocate(boot, bytes)?) };
    let memory: &mut [u8] = match journal.as_mut() {
        Some(pages) => pages.page_bytes(),
        None => &mut [],
    };
    let fs = Reader::open(total, &mut scratch.0, memory, &mut read).map_err(refused)?;
    let mut media = FirmwareMedia { boot, fs };
    let esp = Esp::new(root, boot, files::own_device(boot, image)?);
    let outcome = live_sequence::take(&esp, records, &mut media)?;
    slots::collect(&esp, records);
    Ok(match outcome {
        Outcome::New(m, pages) => {
            // The lab takes the pair: what was tried, and that it is CURRENT.
            say!("live flash: trial {} {}", ascii(&m.token), ascii(&m.commit));
            promoted(&m);
            Some(pages)
        }
        Outcome::StaleBase(token) => {
            say!("live flash: stale base for {}", ascii(&token));
            None
        }
        Outcome::Current => None,
    })
}

struct StagedImage<'boot> {
    pages: ImagePages<'boot>,
    volume: Option<*const u8>,
}

impl StagedImage<'_> {
    unsafe fn mount(&mut self, boot: &BootServices) -> Result<*const u8, Status> {
        if let Some(volume) = self.volume {
            return Ok(volume);
        }
        let volume = slots::mount(boot, &mut self.pages)?;
        self.volume = Some(volume);
        Ok(volume)
    }
}

impl AsRef<[u8]> for StagedImage<'_> {
    fn as_ref(&self) -> &[u8] {
        self.pages.as_ref()
    }
}

struct FirmwareMedia<'boot, 'fs, Read> {
    boot: &'boot BootServices,
    fs: Reader<'fs, Read>,
}

impl<'boot, Read: FnMut(u64, &mut [u8]) -> Result<(), ()>> Media
    for FirmwareMedia<'boot, '_, Read>
{
    type Image = StagedImage<'boot>;

    fn read_record(&mut self, name: &[u8], bytes: &mut [u8]) -> Result<Option<usize>, Status> {
        let Ok(file) = self.fs.file(name) else {
            return Ok(None);
        };
        let size = file.size;
        if size > bytes.len() {
            return Err(VOLUME_CORRUPTED);
        }
        let mut small = Aligned([0; BLOCK]);
        self.fs
            .read_file(file, &mut small.0)
            .map_err(|_| VOLUME_CORRUPTED)?;
        bytes[..size].copy_from_slice(&small.0[..size]);
        Ok(Some(size))
    }

    fn staged_image(&mut self, size: usize) -> Result<Self::Image, Status> {
        let file = self.fs.file(b"kernel.img").map_err(|_| NOT_FOUND)?;
        if file.size != size {
            return Err(VOLUME_CORRUPTED);
        }
        let mut pages = ImagePages::allocate(self.boot, size)?;
        self.fs
            .read_file(file, pages.page_bytes())
            .map_err(|_| VOLUME_CORRUPTED)?;
        Ok(StagedImage {
            pages,
            volume: None,
        })
    }

    fn root_flags(&mut self, name: &[u8]) -> Result<Option<u32>, Status> {
        self.fs.root_flags(name).map_err(|_| VOLUME_CORRUPTED)
    }

    fn trial_intent(&mut self, image: &mut Self::Image, bytes: &mut [u8]) -> Result<usize, Status> {
        // SAFETY: the image pages and the returned firmware path stay live.
        unsafe {
            let mut path = image.mount(self.boot)?;
            let mut handle = null_mut();
            ok((self.boot.locate_device_path)(
                &SIMPLE_FILE_SYSTEM,
                &mut path,
                &mut handle,
            ))?;
            files::root_of(self.boot, handle)?.read_bounded(r"\ramdisk", bytes)
        }
    }
}

fn ascii(bytes: &[u8]) -> &str {
    core::str::from_utf8(bytes).unwrap_or("")
}
