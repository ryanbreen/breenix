//! ioctl_list(2) (Debian buster) numbers and ioctl_kd(2) layouts.
//! Explicit padding and 64-bit user addresses on both Breenix architectures.
pub const GIO_FONTX: u64 = 0x4b6b;
pub const PIO_FONTX: u64 = 0x4b6c;
pub const GIO_UNIMAP: u64 = 0x4b66;
pub const PIO_UNIMAP: u64 = 0x4b67;
pub const PIO_UNIMAPCLR: u64 = 0x4b68;
/// Breenix extension, docs/console/contract.md §1.5.
pub const VT_FONTRESET: u64 = 0x56b1;

#[derive(Clone, Copy, Default)]
#[repr(C)]
pub struct ConsoleFontDesc {
    pub charcount: u16,
    pub charheight: u16,
    pub padding: u32,
    pub chardata: u64,
}

#[derive(Clone, Copy, Default)]
#[repr(C)]
pub struct UnimapDesc {
    pub entry_ct: u16,
    pub padding: [u16; 3],
    /// Array of ioctl_kd(2) unipair values [unicode, fontpos].
    pub entries: u64,
}

#[derive(Clone, Copy, Default)]
#[repr(C)]
pub struct UnimapInit {
    pub advised_hashsize: u16,
    pub advised_hashstep: u16,
    pub advised_hashlevel: u16,
}
