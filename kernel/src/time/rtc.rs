use core::sync::atomic::{AtomicU64, Ordering};
#[cfg(target_arch = "x86_64")]
use x86_64::instructions::port::Port;

#[cfg(target_arch = "x86_64")]
const RTC_ADDR_PORT: u16 = 0x70;
#[cfg(target_arch = "x86_64")]
const RTC_DATA_PORT: u16 = 0x71;

#[cfg(target_arch = "x86_64")]
#[path = "cmos.rs"]
mod cmos;

#[cfg(target_arch = "x86_64")]
const RTC_BINARY_FORMAT: u8 = 0x04;

/// Unix timestamp at boot time
static BOOT_WALL_TIME: AtomicU64 = AtomicU64::new(0);

/// The monotonic time at which the RTC showed BOOT_WALL_TIME. It stays 0 for a
/// time that the loader read, before the monotonic clock began.
static BOOT_READ_AT: AtomicU64 = AtomicU64::new(0);

/// Keep the RTC's second, read just now.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
fn keep_boot_time(timestamp: u64) {
    let (seconds, nanos) = super::get_monotonic_time_ns();
    BOOT_READ_AT.store(seconds * 1_000_000_000 + nanos, Ordering::Relaxed);
    BOOT_WALL_TIME.store(timestamp, Ordering::Relaxed);
}

/// The monotonic time at which the RTC showed `get_boot_wall_time`.
pub(super) fn boot_read_at() -> u64 {
    BOOT_READ_AT.load(Ordering::Relaxed)
}

/// Human-readable date and time
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DateTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

#[derive(Debug, Clone, Copy)]
struct RTCTime {
    second: u8,
    minute: u8,
    hour: u8,
    day: u8,
    month: u8,
    year: u16,
}

#[cfg(target_arch = "x86_64")]
static CMOS_LOCK: spin::Mutex<Option<cmos::Cached>> = spin::Mutex::new(None);

#[cfg(target_arch = "x86_64")]
// Called only with interrupts masked and CMOS_LOCK held for the snapshot.
fn read_rtc_register(reg: u8) -> u8 {
    unsafe {
        let mut addr_port = Port::new(RTC_ADDR_PORT);
        let mut data_port = Port::new(RTC_DATA_PORT);
        addr_port.write(reg);
        data_port.read()
    }
}

#[cfg(test)]
pub(super) fn bcd_to_binary(value: u8) -> u8 {
    ((value & 0xF0) >> 4) * 10 + (value & 0x0F)
}

#[cfg(all(not(test), target_arch = "x86_64"))]
fn bcd_to_binary(value: u8) -> u8 {
    ((value & 0xF0) >> 4) * 10 + (value & 0x0F)
}

/// One attempt at the calendar. The lock and the interrupt mask last no longer.
#[cfg(target_arch = "x86_64")]
fn attempt() -> Option<RTCTime> {
    let hz = super::tsc::frequency_hz();
    // 244 us, rounded down: 1/4096 s is 244.1 us.
    let timing = cmos::Timing { quiet: hz / 4096, budget: hz / 2 };
    let mut now = super::tsc::read_tsc_serialized;
    crate::arch_without_interrupts(|| {
        cmos::attempt(&mut CMOS_LOCK.lock(), &timing, &mut now, read_rtc_register)
    }).map(decode_rtc)
}

/// Attempt what an update of the clock can prevent until it is done (`cmos::read`).
#[cfg(target_arch = "x86_64")]
pub fn between_updates<T>(attempt: impl FnMut() -> Option<T>) -> Option<T> {
    use super::tsc::read_tsc_serialized as now;
    let hz = super::tsc::frequency_hz();
    let pause = || {
        let began = now();
        // 100 us, rounded up.
        while now().wrapping_sub(began) <= hz / 10_000 {
            core::hint::spin_loop();
        }
    };
    cmos::read(attempt, pause)
}

/// The PL031's count is one register, which no update makes unreadable.
#[cfg(target_arch = "aarch64")]
pub fn between_updates<T>(mut attempt: impl FnMut() -> Option<T>) -> Option<T> {
    attempt()
}

#[cfg(target_arch = "x86_64")]
fn decode_rtc(raw: [u8; 7]) -> RTCTime {
    let is_binary = raw[6] & RTC_BINARY_FORMAT != 0;
    let mut time = RTCTime {
        second: raw[0], minute: raw[1], hour: cmos::decode_hour(raw[2], raw[6]),
        day: raw[3], month: raw[4], year: u16::from(raw[5]),
    };

    if !is_binary {
        time.second = bcd_to_binary(time.second);
        time.minute = bcd_to_binary(time.minute);
        time.day = bcd_to_binary(time.day);
        time.month = bcd_to_binary(time.month);
        time.year = bcd_to_binary(time.year as u8) as u16;
    }

    time.year += 2000;

    time
}

#[cfg(test)]
pub(super) fn is_leap_year(year: u16) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

#[cfg(not(test))]
fn is_leap_year(year: u16) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

#[cfg(test)]
pub(crate) fn days_in_month(month: u8, year: u16) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

#[cfg(not(test))]
pub(crate) fn days_in_month(month: u8, year: u16) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn rtc_to_unix_timestamp(rtc: &RTCTime) -> u64 {
    let mut days: u64 = 0;

    for year in 1970..rtc.year {
        days += if is_leap_year(year) { 366 } else { 365 };
    }

    for month in 1..rtc.month {
        days += days_in_month(month, rtc.year) as u64;
    }

    days += (rtc.day - 1) as u64;

    let hours = days * 24 + rtc.hour as u64;
    let minutes = hours * 60 + rtc.minute as u64;
    let seconds = minutes * 60 + rtc.second as u64;

    seconds
}

impl DateTime {
    /// Convert DateTime to Unix timestamp
    #[allow(dead_code)] // Public API used by tests and external code
    pub fn to_unix_timestamp(&self) -> u64 {
        let rtc = RTCTime {
            second: self.second,
            minute: self.minute,
            hour: self.hour,
            day: self.day,
            month: self.month,
            year: self.year,
        };
        rtc_to_unix_timestamp(&rtc)
    }

    /// Create DateTime from Unix timestamp
    pub fn from_unix_timestamp(timestamp: u64) -> Self {
        let seconds = timestamp % 60;
        let total_minutes = timestamp / 60;
        let minutes = total_minutes % 60;
        let total_hours = total_minutes / 60;
        let hours = total_hours % 24;
        let total_days = total_hours / 24;

        // Start from Unix epoch (1970-01-01)
        let mut year = 1970;
        let mut days_remaining = total_days;

        // Calculate year
        loop {
            let days_in_year = if is_leap_year(year) { 366 } else { 365 };
            if days_remaining < days_in_year {
                break;
            }
            days_remaining -= days_in_year;
            year += 1;
        }

        // Calculate month and day
        let mut month = 1;
        let mut day = days_remaining + 1;

        while month <= 12 {
            let days_in_this_month = u64::from(days_in_month(month, year));
            if day <= days_in_this_month {
                break;
            }
            day -= days_in_this_month;
            month += 1;
        }

        DateTime {
            year,
            month,
            day: day as u8,
            hour: hours as u8,
            minute: minutes as u8,
            second: seconds as u8,
        }
    }
}

#[cfg(target_arch = "x86_64")]
pub fn read_rtc_time() -> Result<u64, &'static str> {
    between_updates(glance).ok_or("the RTC gave no calendar")
}

/// Emit the UTC boot sample on the console, including production ARM64 boots
/// which do not install a logger. Called only during RTC initialization.
fn report_boot_time(timestamp: u64, source: &str) {
    let dt = DateTime::from_unix_timestamp(timestamp);
    crate::serial_println!(
        "[clock] Boot time: {:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC",
        dt.year, dt.month, dt.day, dt.hour, dt.minute, dt.second,
    );
    crate::serial_println!("[clock] UTC epoch={} source={}", timestamp, source);
}

/// Initialize RTC and cache boot time
#[cfg(target_arch = "x86_64")]
pub fn init() {
    match read_rtc_time() {
        Ok(timestamp) => {
            keep_boot_time(timestamp);
            let dt = DateTime::from_unix_timestamp(timestamp);
            log::info!(
                "RTC initialized: {:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC",
                dt.year,
                dt.month,
                dt.day,
                dt.hour,
                dt.minute,
                dt.second
            );
            report_boot_time(timestamp, "CMOS");
        }
        Err(e) => {
            log::error!("Failed to initialize RTC: {}", e);
            // Store a default time if RTC read fails
            BOOT_WALL_TIME.store(0, Ordering::Relaxed);
        }
    }
}

// ---------------------------------------------------------------------------
// ARM64: PL031 Real-Time Clock (QEMU virt machine)
// ---------------------------------------------------------------------------
//
// The PL031 is a simple memory-mapped RTC on QEMU's ARM64 virt machine.
// Physical address: 0x0901_0000 (standard QEMU virt layout).
// The Data Register (offset 0x000) returns the current Unix timestamp
// as a 32-bit value, synchronized to the host system clock.
// ---------------------------------------------------------------------------

/// PL031 RTC physical base address on QEMU virt machine.
#[cfg(target_arch = "aarch64")]
const PL031_BASE_PHYS: u64 = 0x0901_0000;

/// PL031 Data Register offset (read-only, returns Unix timestamp).
#[cfg(target_arch = "aarch64")]
const PL031_DR: usize = 0x000;

/// Read the PL031 Data Register via the higher-half direct map.
#[cfg(target_arch = "aarch64")]
fn pl031_read(offset: usize) -> u32 {
    use crate::arch_impl::aarch64::constants::HHDM_BASE;
    let addr = (HHDM_BASE as usize + PL031_BASE_PHYS as usize + offset) as *const u32;
    unsafe { core::ptr::read_volatile(addr) }
}

#[cfg(target_arch = "aarch64")]
pub fn read_rtc_time() -> Result<u64, &'static str> {
    if !crate::platform_config::is_qemu() {
        let dt = super::firmware_rtc::read()?;
        return Ok(dt.to_unix_timestamp());
    }
    let timestamp = pl031_read(PL031_DR) as u64;
    if timestamp == 0 {
        return Err("PL031 RTC returned 0");
    }
    Ok(timestamp)
}

/// Read the current date and time from the RTC
#[cfg(target_arch = "aarch64")]
#[allow(dead_code)]
pub fn read_datetime() -> DateTime {
    match read_rtc_time() {
        Ok(ts) => DateTime::from_unix_timestamp(ts),
        Err(_) => DateTime::from_unix_timestamp(0),
    }
}

/// Initialize RTC and cache boot time.
/// On QEMU: reads PL031 RTC directly.
/// On other platforms (Parallels, VMware): uses UEFI GetTime() from the loader.
#[cfg(target_arch = "aarch64")]
pub fn init() {
    if !crate::platform_config::is_qemu() {
        super::firmware_rtc::init();
        // Use boot wall time from UEFI GetTime() (provided by the loader)
        let loader_time = crate::platform_config::boot_wall_time_utc();
        if loader_time != 0 {
            BOOT_WALL_TIME.store(loader_time, Ordering::Relaxed);
            let dt = DateTime::from_unix_timestamp(loader_time);
            log::info!(
                "UEFI RTC initialized: {:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC",
                dt.year,
                dt.month,
                dt.day,
                dt.hour,
                dt.minute,
                dt.second
            );
            report_boot_time(loader_time, "UEFI");
        } else {
            log::warn!("No RTC available (PL031 absent, UEFI GetTime not provided)");
            BOOT_WALL_TIME.store(0, Ordering::Relaxed);
        }
        return;
    }
    match read_rtc_time() {
        Ok(timestamp) => {
            keep_boot_time(timestamp);
            let dt = DateTime::from_unix_timestamp(timestamp);
            log::info!(
                "PL031 RTC initialized: {:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC",
                dt.year,
                dt.month,
                dt.day,
                dt.hour,
                dt.minute,
                dt.second
            );
            report_boot_time(timestamp, "PL031");
        }
        Err(e) => {
            log::error!("Failed to initialize PL031 RTC: {}", e);
            BOOT_WALL_TIME.store(0, Ordering::Relaxed);
        }
    }
}

/// Fallback for other non-x86, non-aarch64 architectures
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
pub fn read_rtc_time() -> Result<u64, &'static str> {
    Err("RTC not supported on this architecture")
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
#[allow(dead_code)]
pub fn read_datetime() -> DateTime {
    DateTime::from_unix_timestamp(0)
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
pub fn init() {
    BOOT_WALL_TIME.store(0, Ordering::Relaxed);
}

/// Get the cached boot wall time
pub fn get_boot_wall_time() -> u64 {
    BOOT_WALL_TIME.load(Ordering::Relaxed)
}

/// Set the clock to `dt`. Those who count its updates (`rtc_tick`) go on from where
/// they were. A clock that shows no time to go on from is set all the same.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
pub fn write_rtc_time(dt: DateTime) -> Result<(), &'static str> {
    #[cfg(target_arch = "aarch64")]
    if !crate::platform_config::is_qemu() { return Err("Firmware RTC writing awaits persistent VM catch-up"); }
    let second = dt.to_unix_timestamp();
    if between_updates(|| super::rtc_tick::set_clock(second, || write_clock(dt))).is_none() {
        write_clock(dt);
    }
    Ok(())
}

/// The clock takes the second of `dt` to be half over (`cmos::set`). The NMI mask
/// in the index port's top bit stays as it is.
#[cfg(target_arch = "x86_64")]
fn write_clock(dt: DateTime) {
    crate::arch_without_interrupts(|| {
        let mut cache = CMOS_LOCK.lock();
        unsafe {
            let mut index: Port<u8> = Port::new(RTC_ADDR_PORT);
            let mut data: Port<u8> = Port::new(RTC_DATA_PORT);
            let saved = index.read();
            let calendar = [dt.second, dt.minute, dt.hour, dt.day, dt.month, (dt.year % 100) as u8];
            cmos::set(calendar, |register, value| {
                index.write((saved & 0x80) | register);
                match value {
                    Some(value) => { data.write(value); value }
                    None => data.read(),
                }
            });
            index.write(saved);
        }
        *cache = None;
    });
}

/// The clock's time from one look that does not wait: none while an update could be
/// changing it, and none for a clock that is read through the firmware.
#[cfg(target_arch = "x86_64")]
pub fn glance() -> Option<u64> {
    attempt().map(|time| rtc_to_unix_timestamp(&time))
}

#[cfg(target_arch = "aarch64")]
pub fn glance() -> Option<u64> {
    crate::platform_config::is_qemu().then(|| pl031_read(PL031_DR).into())
}

#[cfg(target_arch = "aarch64")]
fn write_clock(dt: DateTime) {
    use crate::arch_impl::aarch64::constants::HHDM_BASE;
    let addr = (HHDM_BASE + PL031_BASE_PHYS + 0x008) as *mut u32;
    unsafe { core::ptr::write_volatile(addr, dt.to_unix_timestamp() as u32); }
}

// ---------------------------------------------------------------------------
// The RTC alarm (need K62); `rtc_alarm` holds the decisions. Breenix takes no
// RTC interrupt: the I/O APIC input stays masked on x86 and Breenix enables no GIC
// input for the PL031, so an alarm only sets its flag (reported as pending).
// Breenix does not set the ACPI RTC wake enable and does not change what the
// firmware left there. claim-lint:ok: kernel/src/arch_impl/x86_64/ioapic.rs init
// masks each pin; no kernel source names PM1 enable or the PL031 SPI.
// ---------------------------------------------------------------------------

/// The clock's name in sysfs. hwclock(8) knows a PC's clock as `rtc_cmos`, and
/// sets it half a second late, as `cmos::set` wants; the other names are a
/// Breenix choice, and say what the time is read from.
pub fn name() -> &'static str {
    #[cfg(target_arch = "x86_64")]
    return "rtc_cmos";
    #[cfg(target_arch = "aarch64")]
    return if crate::platform_config::is_qemu() { "pl031" } else { "uefi" };
}

/// The alarm as the hardware holds it.
pub struct Alarm {
    /// Whether the alarm interrupt is enabled.
    pub enabled: bool,
    /// Whether an enabled alarm has matched since it was last set.
    pub pending: bool,
    pub at: AlarmAt,
}

pub enum AlarmAt {
    /// The PC RTC's [seconds, minutes, hours] alarm bytes, register B, and
    /// whether a day-of-month qualifier restricts the match.
    Daily { raw: [u8; 3], status_b: u8, qualified: bool },
    /// The PL031's match register.
    Counter(u32),
}

/// A new alarm time for `write_alarm`.
pub enum AlarmTime {
    /// [second, minute, hour] from `rtc_alarm::daily_fields`.
    Daily([i32; 3]),
    Counter(u32),
}

/// MC146818A: the alarm bytes, register A's update-in-progress flag,
/// register B's alarm interrupt enable, and register C's alarm flag (reading
/// register C clears its flags). Intel's RTCs add a day-of-month alarm in
/// register D's low six bits, 0 meaning any day (Intel 300641-004US, RTC
/// register D); on an RTC without it those bits read 0.
#[cfg(target_arch = "x86_64")]
const ALARM_REGISTERS: [u8; 3] = [0x01, 0x03, 0x05];
#[cfg(target_arch = "x86_64")]
const STATUS_A: u8 = 0x0a;
#[cfg(target_arch = "x86_64")]
const STATUS_B: u8 = 0x0b;
#[cfg(target_arch = "x86_64")]
const STATUS_C: u8 = 0x0c;
#[cfg(target_arch = "x86_64")]
const STATUS_D: u8 = 0x0d;
#[cfg(target_arch = "x86_64")]
const UIP: u8 = 0x80;
#[cfg(target_arch = "x86_64")]
const AIE: u8 = 0x20;
#[cfg(target_arch = "x86_64")]
const AF: u8 = 0x20;
#[cfg(target_arch = "x86_64")]
const DATE_ALARM: u8 = 0x3f;

/// An alarm match seen in register C, kept until the alarm is next set:
/// reading register C clears the hardware's flag.
#[cfg(target_arch = "x86_64")]
static MATCHED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Read register C, whose alarm flag is a match that nobody has seen yet.
#[cfg(target_arch = "x86_64")]
fn take_match(cmos: &mut dyn FnMut(u8, Option<u8>) -> u8) {
    if cmos(STATUS_C, None) & AF != 0 {
        MATCHED.store(true, Ordering::Relaxed);
        super::rtc_tick::alarm_matched();
    }
}

/// Whether the alarm interrupt is on. A match since the last look is counted
/// (`rtc_tick::alarm_matched`), once for each day's.
#[cfg(target_arch = "x86_64")]
pub fn look_at_alarm() -> bool {
    with_cmos(|cmos| {
        let enabled = cmos(STATUS_B, None) & AIE != 0;
        if enabled {
            take_match(cmos);
        }
        enabled
    })
}

/// What this machine's RTC alarm can hold, if it has one Breenix drives.
#[cfg(target_arch = "x86_64")]
pub fn alarm_kind() -> Option<super::rtc_alarm::Kind> {
    Some(super::rtc_alarm::Kind::Daily)
}

/// Run `f` with the CMOS index/data pair, interrupts masked and the CMOS
/// lock held. Port 0x70 is written with a bare register number, as the
/// calendar reads (`read_rtc_register`) write it; this function does not read it.
#[cfg(target_arch = "x86_64")]
fn with_cmos<R>(f: impl FnOnce(&mut dyn FnMut(u8, Option<u8>) -> u8) -> R) -> R {
    crate::arch_without_interrupts(|| {
        let _cache = CMOS_LOCK.lock();
        let mut index: Port<u8> = Port::new(RTC_ADDR_PORT);
        let mut data: Port<u8> = Port::new(RTC_DATA_PORT);
        f(&mut |register, value| unsafe {
            index.write(register);
            match value {
                Some(value) => { data.write(value); value }
                None => data.read(),
            }
        })
    })
}

/// Run `f` inside register A's quiet window: once the update-in-progress flag
/// reads clear, 244 us pass before the next update, in which bytes 0-9 can be
/// read and written. Each attempt holds the CMOS lock with interrupts masked,
/// reads register A, and when the flag is clear runs `f`, timing the whole
/// attempt with the TSC; an attempt that took 244 us or more (stretched by a
/// system management interrupt, say) is run again, so `f` must be safe to
/// repeat. Between attempts the lock and interrupts are released. After 3 ms
/// (an update holds the flag about 2 ms) without an attempt that fits, this
/// returns an error; `f` has not run unless an attempt overran.
#[cfg(target_arch = "x86_64")]
fn in_quiet_window<R>(mut f: impl FnMut(&mut dyn FnMut(u8, Option<u8>) -> u8) -> R) -> Result<R, &'static str> {
    let hz = super::tsc::frequency_hz();
    let window = match hz / 4096 {
        0 => u64::MAX,
        ticks => ticks,
    };
    let limit = hz / 1000 * 3;
    let start = super::tsc::read_tsc_serialized();
    loop {
        let done = with_cmos(|cmos| {
            let began = super::tsc::read_tsc_serialized();
            if cmos(STATUS_A, None) & UIP != 0 {
                return None;
            }
            let result = f(cmos);
            (super::tsc::read_tsc_serialized().wrapping_sub(began) < window).then_some(result)
        });
        if let Some(result) = done {
            return Ok(result);
        }
        if super::tsc::read_tsc_serialized().wrapping_sub(start) > limit {
            return Err("RTC update did not end");
        }
        core::hint::spin_loop();
    }
}

/// The alarm bytes, register B, and whether register D holds a day-of-month
/// qualifier, read in one quiet window.
#[cfg(target_arch = "x86_64")]
fn alarm_snapshot() -> Result<([u8; 3], u8, bool), &'static str> {
    in_quiet_window(|cmos| {
        let raw = ALARM_REGISTERS.map(|register| cmos(register, None));
        (raw, cmos(STATUS_B, None), cmos(STATUS_D, None) & DATE_ALARM != 0)
    })
}

/// The alarm, read until two timed reads agree. `pending` reads register C
/// only when asked, in the same CMOS hold as the latch update: the flag reads
/// set until the alarm is next set, enabled, or disabled. Callers hold the
/// RTC lock that the setters take (syscall/ioctl.rs), so no setter runs
/// between the reads.
#[cfg(target_arch = "x86_64")]
pub fn read_alarm(pending: bool) -> Result<Alarm, &'static str> {
    use core::sync::atomic::Ordering;
    let mut last = alarm_snapshot()?;
    for _ in 0..3 {
        let next = alarm_snapshot()?;
        if next != last {
            last = next;
            continue;
        }
        let (raw, status_b, qualified) = next;
        let enabled = status_b & AIE != 0;
        let matched = with_cmos(|cmos| {
            if pending && enabled {
                take_match(cmos);
            }
            MATCHED.load(Ordering::Relaxed)
        });
        return Ok(Alarm { enabled, pending: enabled && matched, at: AlarmAt::Daily { raw, status_b, qualified } });
    }
    Err("RTC alarm bytes did not read the same twice")
}

/// Set the alarm time, then the interrupt enable; an absent argument keeps
/// its setting. Each change clears an earlier match (register C and the
/// latch), which a read of the clock is still told of. Without a new time only registers B and C change, which an update
/// does not touch, so there is no wait. A new time is written in one quiet
/// window: the enable is turned off, register D's day-of-month qualifier is
/// cleared (so the alarm matches daily), and the bytes are written; they are
/// read back in a later window. A write or read-back that finds no window, or
/// bytes that differ, starts the next of three attempts. After three failed
/// attempts this is an error: the alarm is unchanged when no attempt began
/// writing, and otherwise the enable is left off.
#[cfg(target_arch = "x86_64")]
pub fn write_alarm(time: Option<AlarmTime>, enable: Option<bool>) -> Result<(), &'static str> {
    use core::sync::atomic::Ordering;
    let fields = match time {
        Some(AlarmTime::Daily(fields)) => Some(fields),
        Some(AlarmTime::Counter(_)) => return Err("the PC RTC alarm is a time of day"),
        None => None,
    };
    let finish = |status: u8, enable: bool| with_cmos(|cmos| {
        cmos(STATUS_B, Some(status));
        cmos(STATUS_C, None);
        MATCHED.store(false, Ordering::Relaxed);
        if enable {
            cmos(STATUS_B, Some(status | AIE));
        }
    });
    let status_b = with_cmos(|cmos| {
        let status = cmos(STATUS_B, None);
        if status & AIE != 0 {
            take_match(cmos);
        }
        status
    });
    let status = status_b & !AIE;
    let enable = enable.unwrap_or(status_b & AIE != 0);
    let Some(fields) = fields else {
        finish(status, enable);
        return Ok(());
    };
    let bytes = super::rtc_alarm::daily_bytes(fields, status);
    let mut began = false;
    for _ in 0..3 {
        let written = in_quiet_window(|cmos| {
            began = true;
            cmos(STATUS_B, Some(status));
            if cmos(STATUS_D, None) & DATE_ALARM != 0 {
                // Intel 300641-004US: bits 7 and 6 are written as 0.
                cmos(STATUS_D, Some(0));
            }
            for (register, byte) in ALARM_REGISTERS.into_iter().zip(bytes) {
                cmos(register, Some(byte));
            }
        });
        if written.is_ok()
            && in_quiet_window(|cmos| ALARM_REGISTERS.map(|register| cmos(register, None))) == Ok(bytes)
        {
            finish(status, enable);
            return Ok(());
        }
    }
    Err(if began { "RTC alarm bytes did not hold" } else { "RTC update did not end" })
}

/// PL031 TRM: the match register, the interrupt mask (bit 0 enables the
/// interrupt), the raw interrupt status, and the interrupt clear register.
#[cfg(target_arch = "aarch64")]
const PL031_MR: usize = 0x004;
#[cfg(target_arch = "aarch64")]
const PL031_IMSC: usize = 0x010;
#[cfg(target_arch = "aarch64")]
const PL031_RIS: usize = 0x014;
#[cfg(target_arch = "aarch64")]
const PL031_ICR: usize = 0x01c;

/// Serializes each read or change of the PL031's alarm registers. It holds whether
/// the match that the raw interrupt status shows has been counted.
#[cfg(target_arch = "aarch64")]
static PL031_ALARM: spin::Mutex<bool> = spin::Mutex::new(false);

/// Whether the alarm interrupt is on. A match since the last look is counted
/// (`rtc_tick::alarm_matched`).
#[cfg(target_arch = "aarch64")]
pub fn look_at_alarm() -> bool {
    alarm_kind().is_some()
        && crate::arch_without_interrupts(|| pl031_take_match(&mut PL031_ALARM.lock()))
}

#[cfg(target_arch = "aarch64")]
fn pl031_take_match(counted: &mut bool) -> bool {
    let enabled = pl031_read(PL031_IMSC) & 1 != 0;
    if enabled && !*counted && pl031_read(PL031_RIS) & 1 != 0 {
        *counted = true;
        super::rtc_tick::alarm_matched();
    }
    enabled
}

#[cfg(target_arch = "aarch64")]
fn pl031_write(offset: usize, value: u32) {
    use crate::arch_impl::aarch64::constants::HHDM_BASE;
    let addr = (HHDM_BASE as usize + PL031_BASE_PHYS as usize + offset) as *mut u32;
    unsafe { core::ptr::write_volatile(addr, value) }
}

/// Only QEMU's PL031 alarm is driven; the persistent VMs' firmware clocks
/// wait for their catch-up, as RTC writes do.
#[cfg(target_arch = "aarch64")]
pub fn alarm_kind() -> Option<super::rtc_alarm::Kind> {
    crate::platform_config::is_qemu().then_some(super::rtc_alarm::Kind::Counter)
}

/// The alarm. The raw interrupt status stays set until the alarm is next set,
/// so `pending` needs no latch here.
#[cfg(target_arch = "aarch64")]
pub fn read_alarm(_pending: bool) -> Result<Alarm, &'static str> {
    if alarm_kind().is_none() { return Err("no RTC alarm"); }
    crate::arch_without_interrupts(|| {
        let _alarm = PL031_ALARM.lock();
        let enabled = pl031_read(PL031_IMSC) & 1 != 0;
        let pending = enabled && pl031_read(PL031_RIS) & 1 != 0;
        Ok(Alarm { enabled, pending, at: AlarmAt::Counter(pl031_read(PL031_MR)) })
    })
}

/// Set the match register, then the interrupt mask; an absent argument keeps
/// its setting. The mask is cleared first and the earlier match cleared
/// before the alarm is enabled again; a read of the clock is still told of it.
#[cfg(target_arch = "aarch64")]
pub fn write_alarm(time: Option<AlarmTime>, enable: Option<bool>) -> Result<(), &'static str> {
    if alarm_kind().is_none() { return Err("no RTC alarm"); }
    let at = match time {
        Some(AlarmTime::Counter(at)) => Some(at),
        Some(AlarmTime::Daily(_)) => return Err("the PL031 alarm is a seconds count"),
        None => None,
    };
    crate::arch_without_interrupts(|| {
        let mut counted = PL031_ALARM.lock();
        let was_on = pl031_take_match(&mut counted);
        let enable = enable.unwrap_or(was_on);
        pl031_write(PL031_IMSC, 0);
        if let Some(at) = at {
            pl031_write(PL031_MR, at);
        }
        pl031_write(PL031_ICR, 1);
        *counted = false;
        pl031_write(PL031_IMSC, u32::from(enable));
    });
    Ok(())
}
