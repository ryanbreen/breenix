//! The first page of a swap area, as mkswap(8) writes it, and swapon(2)'s
//! flags. Compiled unchanged by `tools/swap-host-tests`.
//!
//! The layout is the one `userland/crates/bu-swap` writes, which was observed
//! from the reference mkswap's output: 1024 bytes of boot code, then
//! little-endian 32-bit words for the version, the last usable page, and the
//! count of bad pages, then the UUID and label; the signature is the page's
//! last ten bytes, so its place tells the area's page size.

/// Both architectures map 4 KiB pages, and a slot holds one.
pub const PAGE: usize = 4096;

const WORDS: usize = 1024;
const SIGNATURE: &[u8; 10] = b"SWAPSPACE2";
const VERSION: u32 = 1;

/// swapon(2)'s flags. The man page names them; the values are interface facts
/// from the published ABI header sys/swap.h, as the libc crate does not
/// have them.
pub const SWAP_FLAG_PREFER: u32 = 0x8000;
pub const SWAP_FLAG_PRIO_MASK: u32 = 0x7fff;
pub const SWAP_FLAG_DISCARD: u32 = 0x1_0000;
/// With SWAP_FLAG_DISCARD, one of its two parts alone (swapon(8), --discard):
/// the whole area at swapon, or pages as they are freed.
pub const SWAP_FLAG_DISCARD_ONCE: u32 = 0x2_0000;
pub const SWAP_FLAG_DISCARD_PAGES: u32 = 0x4_0000;
const DISCARDS: u32 = SWAP_FLAG_DISCARD | SWAP_FLAG_DISCARD_ONCE | SWAP_FLAG_DISCARD_PAGES;

/// What a swapon(2) flags argument asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Request {
    /// SWAP_FLAG_PREFER's priority; without the flag the kernel chooses one.
    pub priority: Option<i32>,
    /// Discard the whole area first.
    pub discard: bool,
}

/// A flag this kernel does not know is refused (EINVAL).
pub fn request(flags: u32) -> Option<Request> {
    if flags & !(SWAP_FLAG_PREFER | SWAP_FLAG_PRIO_MASK | DISCARDS) != 0 {
        return None;
    }
    Some(Request {
        priority: (flags & SWAP_FLAG_PREFER != 0).then_some((flags & SWAP_FLAG_PRIO_MASK) as i32),
        discard: flags & SWAP_FLAG_DISCARD != 0 && flags & DISCARDS != SWAP_FLAG_DISCARD | SWAP_FLAG_DISCARD_PAGES,
    })
}

/// The last page of the area the page heads, on a device of `bytes` bytes. The
/// area's pages are 1 to that page; page 0 is the header. A page that is no swap
/// header this kernel can use is refused (EINVAL): no signature where a 4 KiB
/// page has it, another version or byte order, no page to swap to, fewer pages
/// on the device than the header says, or a list of bad pages, which our mkswap
/// does not write.
pub fn last_page(page: &[u8; PAGE], bytes: u64) -> Option<u32> {
    let word = |index: usize| {
        let at = WORDS + 4 * index;
        u32::from_le_bytes([page[at], page[at + 1], page[at + 2], page[at + 3]])
    };
    let (version, last, bad) = (word(0), word(1), word(2));
    let whole = page.ends_with(SIGNATURE)
        && version == VERSION
        && last != 0
        && bad == 0
        && u64::from(last) < bytes / PAGE as u64;
    whole.then_some(last)
}
