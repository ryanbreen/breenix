//! Split virtqueue memory shared with the device.

/// Virtqueue descriptor
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VirtqDesc {
    /// Physical address of the buffer
    pub addr: u64,
    /// Length of the buffer
    pub len: u32,
    /// Descriptor flags
    pub flags: u16,
    /// Index of next descriptor if NEXT flag is set
    pub next: u16,
}

/// Available ring structure
#[repr(C)]
pub struct VirtqAvail {
    /// Available ring flags
    pub flags: u16,
    /// Index where next available entry will be written
    pub idx: u16,
    /// Ring of descriptor indices (actual size is queue_size)
    pub ring: [u16; 256], // Max queue size
}

/// Used ring element
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VirtqUsedElem {
    /// Index of start of used descriptor chain
    pub id: u32,
    /// Total length of descriptor chain written
    pub len: u32,
}

/// Used ring structure
#[repr(C)]
pub struct VirtqUsed {
    /// Used ring flags
    pub flags: u16,
    /// Index where next used entry will be written by device
    pub idx: u16,
    /// Ring of used elements (actual size is queue_size)
    pub ring: [VirtqUsedElem; 256], // Max queue size
}

/// Entry `position` of an available ring, which may have more entries than its
/// type says.
///
/// # Safety
/// `avail` is a ring with more than `position` entries.
pub unsafe fn avail_entry(avail: *mut VirtqAvail, position: u16) -> *mut u16 {
    (&raw mut (*avail).ring).cast::<u16>().add(position as usize)
}

/// Entry `position` of a used ring, as `avail_entry`.
///
/// # Safety
/// `used` is a ring with more than `position` entries.
pub unsafe fn used_entry(used: *mut VirtqUsed, position: u16) -> *mut VirtqUsedElem {
    (&raw mut (*used).ring).cast::<VirtqUsedElem>().add(position as usize)
}
