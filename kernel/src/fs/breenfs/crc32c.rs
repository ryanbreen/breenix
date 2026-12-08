//! CRC-32C (Castagnoli, RFC 3720 appendix B.4), with a streaming interface.
//!
//! Two routines compute the reflected CRC with polynomial 0x82F6_3B78, on a
//! running value that starts at all ones and is inverted at the end:
//! - `update_table`, slicing-by-8: one 8-byte word per step through eight
//!   tables (Kounavis and Berry, "A Systematic Approach to Building High
//!   Performance Software-based CRC Generators", IEEE ISCC 2005);
//! - `update_hardware`, the CPU's CRC-32C instruction, 8 bytes per
//!   instruction: ARMv8 `CRC32CX`/`CRC32CB` or x86 SSE4.2 `CRC32`. Neither
//!   applies the initial or final inversion, so both continue the same
//!   running value.
//!
//! `Crc32c` and `checksum` use the instruction when `hardware_available`
//! finds it, which it decides once (gap plan M5):
//! - ARMv8 at EL1 (the Breenix kernel): ID_AA64ISAR0_EL1.CRC32, bits 19:16,
//!   is nonzero (Arm ARM). Other ARM64 builds of this file run at EL0, where
//!   that register may trap, so they use the instruction only when the
//!   compilation target enables the `crc` feature.
//! - x86-64: CPUID.01H:ECX bit 20, SSE4.2 (Intel SDM, CRC32).
//!
//! Only the CPU that decides is read: the choice assumes the machine's other
//! cores report the same feature, as the cores of one machine do on the
//! targets Breenix runs on (identical virtual CPUs under a hypervisor; one
//! x86 processor model). ARMv8.1-A makes the CRC32 instructions mandatory.

use core::sync::atomic::{AtomicU8, Ordering};

const POLYNOMIAL: u32 = 0x82f6_3b78;

/// `TABLES[0][b]` is the CRC step for byte `b`; `TABLES[k][b]` is that step
/// followed by `k` zero bytes, so eight lookups advance the CRC by a word
/// (claim-lint:ok: tools/breenfs-host-tests/tests/crc32c.rs checks the table
/// routine against a bit-at-a-time reference).
const fn tables() -> [[u32; 256]; 8] {
    let mut t = [[0; 256]; 8];
    let mut i = 0;
    while i < 256 {
        let mut value = i as u32;
        let mut bit = 0;
        while bit < 8 {
            value = (value >> 1) ^ if value & 1 != 0 { POLYNOMIAL } else { 0 };
            bit += 1;
        }
        t[0][i] = value;
        i += 1;
    }
    let mut k = 1;
    while k < 8 {
        let mut i = 0;
        while i < 256 {
            let previous = t[k - 1][i];
            t[k][i] = (previous >> 8) ^ t[0][(previous & 0xff) as usize];
            i += 1;
        }
        k += 1;
    }
    t
}

static TABLES: [[u32; 256]; 8] = tables();

/// Advance `crc` over one byte.
#[inline(always)]
fn table_byte(crc: u32, byte: u8) -> u32 {
    TABLES[0][((crc ^ u32::from(byte)) & 0xff) as usize] ^ (crc >> 8)
}

/// Advance `crc` over the eight bytes of `word`, first byte in the low bits.
#[inline(always)]
fn table_word(crc: u32, word: u64) -> u32 {
    let x = word ^ u64::from(crc);
    let at = |shift: u32| ((x >> shift) & 0xff) as usize;
    TABLES[7][at(0)]
        ^ TABLES[6][at(8)]
        ^ TABLES[5][at(16)]
        ^ TABLES[4][at(24)]
        ^ TABLES[3][at(32)]
        ^ TABLES[2][at(40)]
        ^ TABLES[1][at(48)]
        ^ TABLES[0][at(56)]
}

/// Advance a running value over `bytes`: leading bytes up to an 8-byte
/// boundary, aligned words, then the trailing bytes.
macro_rules! fold {
    ($crc:expr, $bytes:expr, $word:path, $byte:path) => {{
        let mut crc: u32 = $crc;
        // SAFETY: u64 has no invalid bit patterns; head, words and tail
        // cover the slice in order.
        let (head, words, tail) = unsafe { $bytes.align_to::<u64>() };
        for &b in head {
            crc = $byte(crc, b);
        }
        for &w in words {
            crc = $word(crc, u64::from_le(w));
        }
        for &b in tail {
            crc = $byte(crc, b);
        }
        crc
    }};
}

/// Slicing-by-8. Not inlined, so the routine has one address, which
/// `routine` returns and a check compares.
#[inline(never)]
pub fn update_table(crc: u32, bytes: &[u8]) -> u32 {
    fold!(crc, bytes, table_word, table_byte)
}

/// The CRC-32C instruction, one word or one byte at a time. Callers have
/// established that the CPU implements it (`hardware_available`).
#[cfg(target_arch = "aarch64")]
mod hardware {
    use core::arch::aarch64::{__crc32cb, __crc32cd};

    #[inline]
    #[target_feature(enable = "crc")]
    pub(super) unsafe fn word(crc: u32, word: u64) -> u32 {
        __crc32cd(crc, word)
    }
    #[inline]
    #[target_feature(enable = "crc")]
    pub(super) unsafe fn byte(crc: u32, byte: u8) -> u32 {
        __crc32cb(crc, byte)
    }
}

/// The CRC-32C instruction, one word or one byte at a time. SSE4.2's CRC32
/// reads and writes general registers only. It is issued by inline assembly,
/// not through a target feature, so that no SSE register can appear in kernel
/// code that does not save them.
#[cfg(target_arch = "x86_64")]
mod hardware {
    #[inline]
    pub(super) unsafe fn word(crc: u32, word: u64) -> u32 {
        let mut value = u64::from(crc);
        // SAFETY: the caller established SSE4.2; CRC32 touches no memory or flags.
        unsafe {
            core::arch::asm!("crc32 {c}, {w}", c = inout(reg) value, w = in(reg) word,
                options(pure, nomem, nostack, preserves_flags));
        }
        value as u32
    }
    #[inline]
    pub(super) unsafe fn byte(crc: u32, byte: u8) -> u32 {
        let mut value = crc;
        // SAFETY: as for `word`.
        unsafe {
            core::arch::asm!("crc32 {c:e}, {b}", c = inout(reg) value, b = in(reg_byte) byte,
                options(pure, nomem, nostack, preserves_flags));
        }
        value
    }
}

/// The CPU's CRC-32C instruction.
///
/// # Safety
/// The CPU running this implements it (`hardware_available` returned true).
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
#[cfg_attr(target_arch = "aarch64", target_feature(enable = "crc"))]
#[inline(never)]
pub unsafe fn update_hardware(crc: u32, bytes: &[u8]) -> u32 {
    fold!(crc, bytes, hardware::word, hardware::byte)
}

const UNDECIDED: u8 = 0;
const TABLE: u8 = 1;
const HARDWARE: u8 = 2;
static ROUTINE: AtomicU8 = AtomicU8::new(UNDECIDED);

/// Whether this CPU implements the CRC-32C instruction. The first call reads
/// the CPU and later calls reuse its answer; concurrent first calls compute
/// the same answer.
pub fn hardware_available() -> bool {
    match ROUTINE.load(Ordering::Relaxed) {
        TABLE => false,
        HARDWARE => true,
        _ => {
            let present = cpu_reports_crc32c();
            ROUTINE.store(if present { HARDWARE } else { TABLE }, Ordering::Relaxed);
            present
        }
    }
}

#[cfg(all(target_arch = "aarch64", target_os = "breenix"))]
fn cpu_reports_crc32c() -> bool {
    let isar0: u64;
    // SAFETY: the kernel runs at EL1, where ID_AA64ISAR0_EL1 is readable and
    // reading it has no side effect.
    unsafe {
        core::arch::asm!("mrs {}, id_aa64isar0_el1", out(reg) isar0,
            options(nomem, nostack, preserves_flags));
    }
    // CRC32, bits 19:16: 0b0001 means CRC32* and CRC32C* are implemented.
    (isar0 >> 16) & 0xf != 0
}

#[cfg(all(target_arch = "aarch64", not(target_os = "breenix")))]
fn cpu_reports_crc32c() -> bool {
    cfg!(target_feature = "crc")
}

#[cfg(target_arch = "x86_64")]
fn cpu_reports_crc32c() -> bool {
    // SAFETY: x86-64 requires CPUID, and leaf 1 is its basic feature leaf.
    unsafe { core::arch::x86_64::__cpuid(1) }.ecx & (1 << 20) != 0
}

#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
fn cpu_reports_crc32c() -> bool {
    false
}

/// A routine that advances a running CRC-32C value over bytes.
pub type Routine = unsafe fn(u32, &[u8]) -> u32;

/// The routine `Crc32c` and `checksum` run on this CPU: `update_hardware`
/// when `hardware_available`, else `update_table`. They reach a routine only
/// through this choice, so a check of it is a check of theirs.
pub fn routine() -> Routine {
    #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
    if hardware_available() {
        return update_hardware;
    }
    update_table
}

fn update(crc: u32, bytes: &[u8]) -> u32 {
    // SAFETY: `routine` returns `update_hardware` only when
    // `hardware_available` read the CPU and found the instruction.
    unsafe { routine()(crc, bytes) }
}

/// An unfinished CRC-32C calculation.
pub struct Crc32c(u32);

impl Crc32c {
    pub const fn new() -> Self {
        Self(0xffff_ffff)
    }

    pub fn update(&mut self, bytes: &[u8]) {
        self.0 = update(self.0, bytes);
    }

    pub const fn finish(&self) -> u32 {
        self.0 ^ 0xffff_ffff
    }
}

impl Default for Crc32c {
    fn default() -> Self {
        Self::new()
    }
}

pub fn checksum(bytes: &[u8]) -> u32 {
    let mut crc = Crc32c::new();
    crc.update(bytes);
    crc.finish()
}

/// Visit each data block's CRC in file order. Independent blocks can share
/// the hardware loop without changing the checksum stored for any block.
pub fn for_each_block<const BLOCK: usize, E>(
    blocks: &[[u8; BLOCK]],
    mut visit: impl FnMut(u32) -> Result<(), E>,
) -> Result<(), E> {
    #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
    let blocks = if BLOCK % 8 == 0 && blocks.as_ptr().cast::<u64>().is_aligned() && hardware_available() {
        let (groups, tail) = blocks.as_chunks::<4>();
        for group in groups {
            super::preempt::preemption_point();
            // SAFETY: CRC32C is available, and the first block is word-aligned
            // with a whole number of words per block, so every block is aligned.
            for crc in unsafe { checksum_four(group) } {
                visit(crc)?;
            }
        }
        tail
    } else {
        blocks
    };
    for block in blocks {
        super::preempt::preemption_point();
        visit(checksum(block))?;
    }
    Ok(())
}

#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
#[cfg_attr(target_arch = "aarch64", target_feature(enable = "crc"))]
unsafe fn checksum_four<const BLOCK: usize>(blocks: &[[u8; BLOCK]; 4]) -> [u32; 4] {
    let [a, b, c, d] = blocks.each_ref().map(|block| block.as_ptr().cast::<u64>());
    let mut crc = [!0; 4];
    #[cfg(target_arch = "aarch64")]
    let first_unpaired = {
        for index in 0..BLOCK / 16 {
            // SAFETY: the caller established CRC support and word alignment.
            // A pair has word alignment, and the loop visits only complete pairs.
            unsafe {
                let [a0, a1] = *a.cast::<[u64; 2]>().add(index);
                let [b0, b1] = *b.cast::<[u64; 2]>().add(index);
                let [c0, c1] = *c.cast::<[u64; 2]>().add(index);
                let [d0, d1] = *d.cast::<[u64; 2]>().add(index);
                crc[0] = hardware::word(crc[0], u64::from_le(a0));
                crc[1] = hardware::word(crc[1], u64::from_le(b0));
                crc[2] = hardware::word(crc[2], u64::from_le(c0));
                crc[3] = hardware::word(crc[3], u64::from_le(d0));
                crc[0] = hardware::word(crc[0], u64::from_le(a1));
                crc[1] = hardware::word(crc[1], u64::from_le(b1));
                crc[2] = hardware::word(crc[2], u64::from_le(c1));
                crc[3] = hardware::word(crc[3], u64::from_le(d1));
            }
        }
        BLOCK / 16 * 2
    };
    #[cfg(target_arch = "x86_64")]
    let first_unpaired = 0;
    for index in first_unpaired..BLOCK / 8 {
        // SAFETY: the caller checked alignment and the CPU feature. Each
        // pointer stays within its block, and u64 accepts all byte patterns.
        // A typed load gives strict-alignment targets a full word at once.
        unsafe {
            crc[0] = hardware::word(crc[0], u64::from_le(*a.add(index)));
            crc[1] = hardware::word(crc[1], u64::from_le(*b.add(index)));
            crc[2] = hardware::word(crc[2], u64::from_le(*c.add(index)));
            crc[3] = hardware::word(crc[3], u64::from_le(*d.add(index)));
        }
    }
    crc.map(|value| !value)
}
