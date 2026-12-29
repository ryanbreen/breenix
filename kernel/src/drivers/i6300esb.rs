//! Intel 6300ESB watchdog transport.
//!
//! Register contract: Intel 300641-004US, sections 16.4.15--16.5.3:
//! https://www.intel.cn/content/dam/doc/datasheet/6300esb-io-controller-hub-datasheet.pdf
//! Emulation contract (including access widths and the 30 ns clock):
//! https://github.com/qemu/qemu/blob/v11.0.3/hw/watchdog/wdt_i6300esb.c
//!
//! QEMU's i6300esb_timer_expired sets previous_reboot_flag and its reset
//! callback deliberately preserves it. A watchdog reset within the same QEMU
//! process therefore supports previous-expired=1; a new process does not.
//! QEMU returns zero for preload reads, so readback verifies config/lock and
//! tracks whether this transport programmed the preloads, not their contents.
//! claim-lint:ok: 2/2 preload offsets (0x00, 0x04) return 0 in QEMU v11.0.3's
//! i6300esb_mem_readl, at the QEMU source URL above.

use super::watchdog_round::Transport;

const CONFIG: u16 = 0x60;
const LOCK: u16 = 0x68;
const PRELOAD1: u16 = 0;
const PRELOAD2: u16 = 4;
const RELOAD: u16 = 0x0c;
const TIMEOUT: u16 = 1 << 9;
const KICK: u16 = 1 << 8;
const ENABLE: u8 = 2;
const LOCKED: u8 = 1;
// Interrupt disabled; output/reset enabled (bit 5 is active low); prescale 2^15.
const CONFIGURED: u16 = 3;
const CONFIG_MASK: u16 = 0x27;
// ceil(120 seconds / (2^15 * 30 ns)) = 122071 ticks, split over both stages.
// QEMU uses preload directly, whereas the physical counter counts zero too.
// claim-lint:ok: 2/2 preload register descriptions specify zero-based counting
// in Intel 300641-004US sections 16.4.18 and 16.4.19, at the datasheet URL above.
const PRELOADS: [u32; 2] = [61_035, 61_036];

/// Exact-width PCI config and BAR0 accesses, also implemented by the host model.
pub trait Bus {
    fn config_read16(&mut self, offset: u16) -> u16;
    fn reload(&mut self) {
        self.mmio_write8(RELOAD, 0x80);
        self.mmio_write8(RELOAD, 0x86);
        self.mmio_write16(RELOAD, KICK);
    }
    fn config_write16(&mut self, offset: u16, value: u16);
    fn config_read8(&mut self, offset: u16) -> u8;
    fn config_write8(&mut self, offset: u16, value: u8);
    fn mmio_read16(&mut self, offset: u16) -> u16;
    fn mmio_write8(&mut self, offset: u16, value: u8);
    fn mmio_write16(&mut self, offset: u16, value: u16);
    fn mmio_write32(&mut self, offset: u16, value: u32);
}

pub struct State {
    config: u16,
    lock: u8,
    preloads_programmed: bool,
}

/// A single feeding thread owns this transport; no interrupt handler feeds it.
pub struct Watchdog<B> {
    bus: B,
    previous_expired: bool,
    preloads_programmed: bool,
}

impl<B: Bus> Watchdog<B> {
    /// Capture and clear the sticky timeout status without enabling or feeding.
    pub fn new(bus: B) -> Self {
        let mut watchdog = Self {
            bus,
            previous_expired: false,
            preloads_programmed: false,
        };
        watchdog.previous_expired = watchdog.bus.mmio_read16(RELOAD) & TIMEOUT != 0;
        if watchdog.previous_expired {
            watchdog.unlock();
            watchdog.bus.mmio_write16(RELOAD, TIMEOUT);
        }
        watchdog
    }

    pub fn previous_expired(&self) -> bool {
        self.previous_expired
    }

    fn unlock(&mut self) {
        self.bus.mmio_write8(RELOAD, 0x80);
        self.bus.mmio_write8(RELOAD, 0x86);
    }
}

impl<B: Bus> Transport for Watchdog<B> {
    type State = State;

    fn configured(state: &State) -> bool {
        state.preloads_programmed
            && state.config & CONFIG_MASK == CONFIGURED
            && state.lock & 7 == ENABLE | LOCKED
    }

    fn get(&mut self) -> Result<State, &'static str> {
        let raw = self.bus.config_read16(CONFIG);
        // QEMU's ESB_WDT_INTTYPE mask is 0x11, so writing the disabled
        // encoding 3 reads back as 1. Decode that emulator encoding here;
        // reset, prescaler and enable/lock readback stay independently checked.
        let config = if raw & 3 == 1 { raw | 2 } else { raw };
        Ok(State {
            config,
            lock: self.bus.config_read8(LOCK),
            preloads_programmed: self.preloads_programmed,
        })
    }

    fn set(&mut self) -> Result<(), &'static str> {
        let lock = self.bus.config_read8(LOCK);
        if lock & LOCKED != 0 && lock & 6 != ENABLE {
            return Err("i6300esb locked in unsafe mode");
        }
        self.bus.config_write16(CONFIG, CONFIGURED);
        self.unlock();
        self.bus.mmio_write32(PRELOAD1, PRELOADS[0]);
        self.unlock();
        self.bus.mmio_write32(PRELOAD2, PRELOADS[1]);
        self.preloads_programmed = true;
        self.bus.config_write8(LOCK, ENABLE);
        self.bus.config_write8(LOCK, ENABLE | LOCKED);
        if !Self::configured(&self.get()?) {
            return Err("i6300esb configuration readback");
        }
        Ok(())
    }

    fn reset(&mut self) -> Result<(), &'static str> {
        self.bus.reload();
        Ok(())
    }
}

#[cfg(all(target_arch = "aarch64", not(test)))]
mod hardware {
    use super::Bus;

    pub struct MmioBus {
        pub(super) config: usize,
        pub(super) bar0: usize,
    }

    // These registers require 16-bit CONFIG and 8-bit LOCK transactions.
    // pci's byte/word helpers use dword RMW, which QEMU does not dispatch to
    // the watchdog config callbacks. Use native ECAM widths instead.
    // DSB orders each Device access, including between ECAM and BAR0.
    fn ordered_read8(address: usize) -> u8 {
        let value: u32;
        unsafe {
            core::arch::asm!("ldrb {value:w}, [{address}]", "dsb osh",
                address = in(reg) address, value = out(reg) value,
                options(nostack, preserves_flags));
        }
        value as u8
    }

    fn ordered_read16(address: usize) -> u16 {
        let value: u32;
        unsafe {
            core::arch::asm!("ldrh {value:w}, [{address}]", "dsb osh",
                address = in(reg) address, value = out(reg) value,
                options(nostack, preserves_flags));
        }
        value as u16
    }

    fn ordered_write<T: Into<u32>>(address: usize, value: T) {
        let value = value.into();
        // HVF cannot decode a stage-2 MMIO abort from pre/post-indexed
        // stores (ISV=0). A volatile Rust store can be folded into that
        // form, so fix the addressing mode as well as the access width.
        macro_rules! store {
            ($instruction:literal) => {
                core::arch::asm!(
                    concat!($instruction, " {value:w}, [{address}]"),
                    "dsb osh",
                    address = in(reg) address,
                    value = in(reg) value,
                    options(nostack, preserves_flags),
                )
            };
        }
        unsafe {
            match core::mem::size_of::<T>() {
                1 => store!("strb"),
                2 => store!("strh"),
                4 => store!("str"),
                _ => unreachable!(),
            }
        }
    }

    impl Bus for MmioBus {
        fn reload(&mut self) {
            let (seconds, ns) = crate::time::get_monotonic_time_ns();
            let now = seconds.saturating_mul(1000).saturating_add(ns / 1_000_000);
            crate::fs::devfs::watchdog::feed(super::Deadline {
                bus: MmioBus { config: self.config, bar0: self.bar0 },
                health: now.saturating_add(120_000),
            });
        }
        fn config_read16(&mut self, offset: u16) -> u16 {
            u16::from_le(ordered_read16(self.config + usize::from(offset)))
        }
        fn config_write16(&mut self, offset: u16, value: u16) {
            ordered_write(self.config + usize::from(offset), value.to_le());
        }
        fn config_read8(&mut self, offset: u16) -> u8 {
            ordered_read8(self.config + usize::from(offset))
        }
        fn config_write8(&mut self, offset: u16, value: u8) {
            ordered_write(self.config + usize::from(offset), value);
        }
        fn mmio_read16(&mut self, offset: u16) -> u16 {
            u16::from_le(ordered_read16(self.bar0 + usize::from(offset)))
        }
        fn mmio_write8(&mut self, offset: u16, value: u8) {
            ordered_write(self.bar0 + usize::from(offset), value);
        }
        fn mmio_write16(&mut self, offset: u16, value: u16) {
            ordered_write(self.bar0 + usize::from(offset), value.to_le());
        }
        fn mmio_write32(&mut self, offset: u16, value: u32) {
            ordered_write(self.bar0 + usize::from(offset), value.to_le());
        }
    }
}

#[cfg(all(target_arch = "aarch64", not(test)))]
pub use hardware::MmioBus;

// Intel 300641-004US §§16.4.18–19. Use the same prescale and clock
// as PRELOADS. Split across both stages, rounding up.
pub(crate) fn preloads(health: u64, user: Option<u64>, now: u64) -> Option<[u32; 2]> {
    let end = user.map_or(health, |deadline| deadline.min(health));
    if end <= now { return None; }
    let ticks = ((end - now).min(120_000) * 1_000_000).div_ceil(30 << 15).max(2) as u32;
    Some([ticks / 2, ticks - ticks / 2])
}

// On x86 the PCI timer belongs to /dev/watchdog alone. Intel
// 300641-004US §§16.4.15–19. Leave LOCKED clear for magic close.
#[cfg(any(target_arch = "x86_64", test))]
impl<B: Bus> Watchdog<B> {
    pub(crate) fn reload(&mut self, user: Option<u64>, now: u64) {
        let Some(end) = user else {
            self.bus.config_write8(LOCK, 0);
            return;
        };
        let Some([first, second]) = preloads(end, None, now) else { return; };
        if self.bus.config_read8(LOCK) & ENABLE == 0 {
            self.bus.config_write16(CONFIG, CONFIGURED);
        }
        self.unlock();
        self.bus.mmio_write32(PRELOAD1, first);
        self.unlock();
        self.bus.mmio_write32(PRELOAD2, second);
        self.bus.config_write8(LOCK, ENABLE);
        self.bus.reload();
    }
}

#[cfg(all(target_arch = "x86_64", not(test)))]
#[path = "i6300esb_x86.rs"]
mod x86;
#[cfg(all(target_arch = "x86_64", not(test)))]
pub(crate) use x86::{discover, Deadline};

/// Shared reload registers. The earlier of the two watchdog deadlines
/// wins. A user ping cannot extend the kernel's last healthy round.
#[cfg(all(target_arch = "aarch64", not(test)))]
pub(crate) struct Deadline {
    bus: MmioBus,
    health: u64,
}

#[cfg(all(target_arch = "aarch64", not(test)))]
impl Deadline {
    pub(crate) fn reload(&mut self, user: Option<u64>, now: u64) {
        let Some([first, second]) = preloads(self.health, user, now) else { return; };
        for (register, count) in [(PRELOAD1, first), (PRELOAD2, second)] {
            self.bus.mmio_write8(RELOAD, 0x80);
            self.bus.mmio_write8(RELOAD, 0x86);
            self.bus.mmio_write32(register, count);
        }
        self.bus.mmio_write8(RELOAD, 0x80);
        self.bus.mmio_write8(RELOAD, 0x86);
        self.bus.mmio_write16(RELOAD, KICK);
    }
}
#[cfg(all(target_arch = "aarch64", not(test)))]
use crate::drivers::pci;
#[cfg(all(target_arch = "aarch64", not(test)))]
#[path = "i6300esb_discover.rs"]
mod probe;
#[cfg(all(target_arch = "aarch64", not(test)))]
pub use probe::discover;

#[cfg(all(target_arch = "aarch64", not(any(test, feature = "testing", feature = "boot_tests"))))]
mod feeder {
    use super::{discover, Bus, Watchdog};
    use crate::drivers::watchdog_round::{feed, health, wait};

    fn run<B: Bus>(mut device: Watchdog<B>) -> Result<(), &'static str> {
        crate::serial_println!("\n[watchdog] previous-expired={}", u8::from(device.previous_expired()));
        let mut announced = false;
        let mut rounds = 0u64;
        loop {
            match feed(&mut device, health) {
                Ok(rearmed) => {
                    if announced {
                        rounds += 1;
                        if rounds % 3 == 0 { crate::serial_println!("[watchdog] healthy feeds={}", rounds); }
                    }
                    if rearmed || !announced {
                        crate::serial_println!("\n[watchdog] armed seconds=120 action=hard-reset health=root-io,root-inode");
                        announced = true;
                    }
                }
                Err(reason) => crate::serial_println!("[watchdog] round failed; retrying: {}", reason),
            }
            wait(20_000)?;
        }
    }

    pub fn start() {
        let device = discover();
        if device.is_err() { crate::serial_println!("[watchdog] disabled: no device"); }
        // The boot CPU can remain in its boot/idle context; secondary CPUs
        // dispatch ordinary pinned kthreads after SMP bring-up.
        let Some(cpu) = (1..crate::arch_impl::aarch64::smp::MAX_CPUS)
            .find(|&cpu| crate::arch_impl::aarch64::smp::is_cpu_online(cpu)) else {
                crate::serial_println!("[watchdog] feeder could not start: no scheduling CPU");
                return;
            };
        #[cfg(feature = "watchdog_fault_inject")]
        if crate::task::kthread::kthread_run_on_cpu(|| {
            if let Err(reason) = fault() { crate::serial_println!("[watchdog-fault] request failed: {}", reason); }
        }, "watchdog-fault", cpu).is_err() {
            crate::serial_println!("[watchdog-fault] thread could not start");
        }
        let Ok(device) = device else { return; };
        if crate::task::kthread::kthread_run_on_cpu(move || {
            if let Err(reason) = run(device) { crate::serial_println!("[watchdog] stopped: {}", reason); }
        }, "watchdog", cpu).is_err() {
            crate::serial_println!("[watchdog] feeder could not start");
        }
    }

    #[cfg(feature = "watchdog_fault_inject")]
    fn fault() -> Result<(), &'static str> {
        use crate::drivers::watchdog_fault_intent::{parse, Mode};
        let path = "/etc/breenix/watchdog-fault";
        let bytes = crate::fs::vfs::read_config(path, 32).map_err(|_| "fault intent unreadable")?;
        let Some(mode) = parse(&bytes)? else { return Ok(()); };
        let file = crate::fs::namei::resolve_file(path).map_err(|_| "fault intent absent")?;
        let node = &file.node;
        node.filesystem.resize(node, 0, false, &|_| Ok(())).map_err(|_| "fault intent resize")?;
        node.filesystem.sync().map_err(|_| "fault intent sync")?;
        wait(180_000)?;
        if mode == Mode::HealthHang {
            return crate::fs::vfs::root_filesystem().map_err(|_| "fault root absent")?
                .hold_writer(&|| {
                    crate::serial_println!("\n[watchdog-fault] trigger health-hang");
                    loop { crate::arch_halt_with_interrupts(); }
                }).map_err(|_| "fault writer unavailable");
        }
        crate::serial_println!("\n[watchdog-fault] trigger feeder-hang");
        unsafe { core::arch::asm!("msr daifset, #0xf", options(nomem, nostack)); }
        loop { unsafe { core::arch::asm!("wfi", options(nomem, nostack)); } }
    }
}

#[cfg(all(target_arch = "aarch64", not(any(test, feature = "testing", feature = "boot_tests"))))]
pub use feeder::start;
