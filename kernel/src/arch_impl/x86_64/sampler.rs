//! For measuring, and taken out again before the merge: a sampler of one CPU by its cycle counter (Intel SDM
//! vol. 3B, "Architectural Performance Monitoring"): each overflow of fixed
//! counter 1 is an NMI, which stores the time, the address, and the callers.

use alloc::string::String;
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use x86_64::registers::model_specific::Msr;
use x86_64::structures::idt::InterruptStackFrame;

const PERIOD: u64 = 36_007;
const WORDS: usize = 16;
const RECORDS: usize = 4096 / (WORDS * 8);
const PAGES: usize = 3072;
static FRAMES: [AtomicU64; PAGES] = [const { AtomicU64::new(0) }; PAGES];
static NEXT: AtomicUsize = AtomicUsize::new(0);
static READ: AtomicUsize = AtomicUsize::new(0);
static USED: AtomicBool = AtomicBool::new(false);
static ON: AtomicBool = AtomicBool::new(false);

fn msr(number: u32) -> u64 {
    unsafe { Msr::new(number).read() }
}

fn set_msr(number: u32, value: u64) {
    unsafe { Msr::new(number).write(value) }
}

fn arm() {
    set_msr(0x30a, (1u64 << 48) - PERIOD);
}

pub fn used() -> bool {
    USED.load(Ordering::Relaxed)
}

pub fn start() {
    for frame in &FRAMES {
        if frame.load(Ordering::Relaxed) == 0 {
            if let Some(new) = crate::memory::frame_allocator::allocate_frame() {
                frame.store(new.start_address().as_u64(), Ordering::Relaxed);
            }
        }
    }
    NEXT.store(0, Ordering::SeqCst);
    READ.store(0, Ordering::SeqCst);
    USED.store(true, Ordering::SeqCst);
    x86_64::instructions::interrupts::without_interrupts(|| {
        set_msr(0x38f, 0);
        set_msr(0x38d, 0xb0);
        set_msr(0x390, msr(0x38e));
        arm();
        super::apic::write_performance_lvt();
        ON.store(true, Ordering::SeqCst);
        set_msr(0x38f, 1 << 33);
    });
}

fn slot(index: usize) -> Option<*mut u64> {
    let frame = FRAMES.get(index / RECORDS)?.load(Ordering::Relaxed);
    if frame == 0 {
        return None;
    }
    let page = crate::memory::physical_memory_offset() + frame;
    Some(unsafe { page.as_mut_ptr::<u64>().add(index % RECORDS * WORDS) })
}

/// Whether the page at `address` may be read, by the loaded tables.
fn readable(address: u64) -> bool {
    let window = crate::memory::physical_memory_offset().as_u64();
    let mut table = msr_cr3() & !0xfff;
    for level in (0..4).rev() {
        let index = (address >> (12 + 9 * level)) & 511;
        let entry = unsafe { ((window + table + index * 8) as *const u64).read_volatile() };
        if entry & 1 == 0 {
            return false;
        }
        if level > 0 && level < 3 && entry & (1 << 7) != 0 {
            return true;
        }
        table = entry & 0x000f_ffff_ffff_f000;
    }
    true
}

fn msr_cr3() -> u64 {
    x86_64::registers::control::Cr3::read().0.start_address().as_u64()
}

/// From the NMI handler: whether this NMI is the sampler's. `rbp` is the
/// interrupted one.
pub fn take(frame: &InterruptStackFrame, rbp: u64) -> bool {
    if !ON.load(Ordering::Relaxed) || msr(0x38e) & (1 << 33) == 0 {
        return false;
    }
    let index = NEXT.fetch_add(1, Ordering::Relaxed);
    let Some(at) = slot(index) else {
        ON.store(false, Ordering::Relaxed);
        set_msr(0x38f, 0);
        set_msr(0x390, 1 << 33);
        return true;
    };
    let mut words = [0u64; WORDS];
    words[0] = super::timer::rdtsc();
    words[1] = frame.instruction_pointer.as_u64();
    if frame.code_segment.0 & 3 == 0 {
        let mut base = rbp;
        let mut low = frame.stack_pointer.as_u64();
        let mut page = 0;
        for word in &mut words[2..] {
            if base < low || base > low + 0x8000 || base & 7 != 0 {
                break;
            }
            for need in [base & !0xfff, (base + 8) & !0xfff] {
                if need != page && !readable(need) {
                    base = 0;
                    break;
                }
                page = need;
            }
            if base == 0 {
                break;
            }
            *word = unsafe { ((base + 8) as *const u64).read_volatile() };
            low = base + 16;
            base = unsafe { (base as *const u64).read_volatile() };
        }
    }
    unsafe { core::ptr::copy_nonoverlapping(words.as_ptr(), at, WORDS) };
    set_msr(0x390, 1 << 33);
    arm();
    super::apic::write_performance_lvt();
    true
}

/// The next records as text, after `stop`.
pub fn dump() -> Option<String> {
    ON.store(false, Ordering::SeqCst);
    x86_64::instructions::interrupts::without_interrupts(|| {
        set_msr(0x38f, 0);
        set_msr(0x390, 1 << 33);
    });
    let mut text = String::new();
    let end = NEXT.load(Ordering::SeqCst).min(PAGES * RECORDS);
    let first = READ.fetch_add(1024, Ordering::SeqCst);
    let _ = writeln!(text, "# {} of {} dump {:x}", first, end, dump as *const () as usize);
    for index in first..end.min(first + 1024) {
        let at = slot(index)?;
        for word in 0..WORDS {
            let value = unsafe { at.add(word).read() };
            if value == 0 {
                break;
            }
            let _ = write!(text, "{:x} ", value);
        }
        text.push('\n');
    }
    Some(text)
}
