//! `/dev/sound` and the console's tone (`docs/devices/sound.md`).
//!
//! Each open description is a voice: a short queue of samples, and a tone. One
//! kernel thread owns the device. While anything sounds it adds the voices, a
//! period at a time as the device takes one, and otherwise it stops the stream
//! and sleeps. A program only ever touches its own voice, so it cannot hold up
//! the device or another program, and its voice goes with its last descriptor.
//!
//! Lock order: a voice's queue of writers, `VOICES`, a voice's samples. The
//! close hook, which may run under PROCESS_MANAGER, takes only the last two and
//! `CONSOLE`, each by itself.

pub mod mixer;

use crate::drivers::virtio::sound_mmio::{self, Device};
use crate::fs::devfs::seat::Admission;
use crate::ipc::object::IpcFile;
use crate::ipc::poll::events::POLLOUT;
use crate::sync::{IrqSpinLock, SpinLock};
use crate::syscall::errno::{EAGAIN, EBUSY, EINTR, EINVAL, ENOMEM, ENOTTY, ENXIO, EPERM};
use crate::task::first_use::FirstUse;
use crate::task::kthread::{service, KthreadHandle};
use crate::task::park::{self, WaitEnd, WaitMode};
use crate::task::waitqueue::WaitQueue;
use crate::window::events::now_ns;
use alloc::sync::Arc;
use core::sync::atomic::{fence, AtomicBool, Ordering};
use mixer::{Frame, Quiet, Sum, Tone, PERIOD, RATE};

/// ioctl_console(2)'s requests for a tone.
const KIOCSOUND: u64 = 0x4b2f;
const KDMKTONE: u64 = 0x4b30;

const MAX_VOICES: usize = 32;
/// The most bytes one write copies in.
const MAX_WRITE: usize = 64 * 1024;
const PERIOD_NS: u64 = PERIOD as u64 * 1_000_000_000 / RATE as u64;
/// The stream keeps running this long into a silence, so the sounds of a busy
/// hand do not each start it anew.
const LINGER_NS: u64 = 1_000_000_000;
/// How long a sound's first period waits alone for the program's second.
const BEGIN_NS: u64 = 2_000_000;
/// A device that takes nothing for this long plays nothing.
const STALL_NS: u64 = 250_000_000;
/// How long to do without a device that failed before trying it again.
const RETRY_NS: u64 = 5_000_000_000;

struct Voice {
    samples: SpinLock<mixer::Voice>,
    /// Woken when there is room.
    writers: Arc<WaitQueue>,
    admission: Admission,
}

// Both are taken when a descriptor's last reference drops, which can be in the scheduler.
static VOICES: IrqSpinLock<[Option<Arc<Voice>>; MAX_VOICES]> = IrqSpinLock::new([const { None }; MAX_VOICES]);
/// The tone of the console's requests, which has no owner to go with.
static CONSOLE: IrqSpinLock<Tone> = IrqSpinLock::new(Tone::new());

/// What the player sleeps on: the device's interrupt, and new sound while it
/// listens for some.
static WAKE: WaitQueue = WaitQueue::new();
static EVENT: AtomicBool = AtomicBool::new(false);
static LISTENING: AtomicBool = AtomicBool::new(true);

/// The device's interrupt.
pub fn device_event() {
    EVENT.store(true, Ordering::Release);
    WAKE.try_notify_from_irq(1);
}

/// Sleep until an event or `until`.
pub fn wait(until: Option<u64>) {
    let _ = park::wait(&WAKE, || EVENT.swap(false, Ordering::AcqRel), until, WaitMode::Uninterruptible);
}

/// A voice or the console's tone has something to play.
fn play_on() {
    // Pairs with the fence in `listen_unless`: this side sees the player
    // listen, or the player sees the new sound.
    fence(Ordering::SeqCst);
    if LISTENING.load(Ordering::Relaxed) {
        EVENT.store(true, Ordering::Release);
        WAKE.notify_all();
    }
}

/// The next period of all that sounds. Whether anything does.
fn mix(period: &mut [Frame; PERIOD]) -> bool {
    let mut sum: Sum = [[0; 2]; PERIOD];
    let mut sounding = CONSOLE.lock().mix(&mut sum);
    for voice in VOICES.lock().iter().flatten() {
        {
            let mut samples = voice.samples.lock();
            if !voice.admission.holds() {
                samples.clear();
            } else if samples.mix(&mut sum) {
                sounding = true;
            } else {
                continue;
            }
        }
        voice.writers.notify_all_deferred();
    }
    mixer::finish(&sum, period);
    sounding
}

fn sounding() -> bool {
    CONSOLE.lock().sounding() || VOICES.lock().iter().flatten().any(|voice| voice.samples.lock().sounding())
}

/// Whether a program is late with the next period of its sound.
fn late() -> bool {
    VOICES.lock().iter().flatten().any(|voice| voice.samples.lock().late())
}

/// Have new sound wake the player, unless `ready` already.
fn listen_unless(ready: impl FnOnce() -> bool) -> bool {
    LISTENING.store(true, Ordering::Relaxed);
    fence(Ordering::SeqCst);
    let ready = ready();
    LISTENING.store(!ready, Ordering::Relaxed);
    ready
}

/// Sleep until something sounds.
fn idle() {
    while !listen_unless(sounding) {
        wait(None);
    }
}

/// Play until a second of silence.
fn play(device: &mut Device) -> Result<(), &'static str> {
    device.prepare()?;
    let mut started = false;
    // A sound began: until then its program may still be writing its start.
    let mut begun = now_ns() + BEGIN_NS;
    // The silent periods since the last sound, and when that was.
    let (mut quiet, mut heard) = (Quiet::new(), now_ns());
    let mut taken = heard;
    loop {
        while let Some(buffer) = device.free() {
            // A period without a late program's part is a gap in its sound, so
            // let it catch up while the device has another one to play.
            let ready = || match quiet.is_over() {
                true => sounding(),
                false => device.holds() == 0 || started && now_ns() >= begun || !late(),
            };
            if !listen_unless(ready) {
                break;
            }
            if quiet.is_over() {
                begun = now_ns() + BEGIN_NS;
            }
            let sounded = mix(device.period(buffer));
            if sounded {
                heard = now_ns();
            }
            if quiet.passes(sounded) {
                device.queue(buffer);
            }
        }
        if !started {
            device.start()?;
            started = true;
            // The answer may have come with the wake of a late program.
            continue;
        }
        let now = now_ns();
        if quiet.is_over() && now - heard >= LINGER_NS {
            return Ok(());
        }
        wait(Some(match device.holds() {
            0 => heard + LINGER_NS,
            _ if now < begun => begun,
            _ => taken + STALL_NS,
        }));
        if device.reclaim() || device.holds() == 0 {
            taken = now_ns();
        } else if now_ns() - taken >= STALL_NS {
            return Err("it takes no samples");
        }
    }
}

/// Let what sounds pass in its own time without the device, until `until`.
fn discard(until: u64) {
    let mut period = [[0; 2]; PERIOD];
    let mut next = now_ns();
    while next < until && mix(&mut period) {
        next += PERIOD_NS;
        wait(Some(next));
    }
}

fn player() {
    let Some(mut device) = sound_mmio::take() else { return };
    let mut retry = 0;
    loop {
        idle();
        if now_ns() >= retry {
            let played = play(&mut device);
            // Whatever it still holds comes back with the stream's release. A
            // device that did not answer gets no more requests: it starts over.
            let stopped = device.stop().or_else(|_| device.reset());
            match played.and(stopped) {
                Ok(()) => retry = 0,
                Err(why) => {
                    if retry == 0 {
                        log::warn!("sound: {why}");
                    }
                    retry = now_ns() + RETRY_NS;
                }
            }
        }
        discard(retry);
    }
}

/// Start the player at the first use, outside PROCESS_MANAGER.
fn start() -> Result<(), u64> {
    static PLAYER: FirstUse<KthreadHandle> = FirstUse::new();
    sound_mmio::irq().ok_or(ENXIO as u64)?;
    PLAYER.start(|| service(player, "sound")).map(|_| ()).map_err(|_| ENOMEM as u64)
}

/// The console requests that `console_tone` runs. A machine without a sound
/// device has none, as before.
pub fn handles(request: u64) -> bool {
    matches!(request, KIOCSOUND | KDMKTONE) && sound_mmio::irq().is_some()
}

/// A console's tone, for a caller that may set it.
pub fn console_tone(request: u64, argument: u64) -> Result<(), i32> {
    start().map_err(|error| error as i32)?;
    ask(&mut CONSOLE.lock(), request, argument);
    play_on();
    Ok(())
}

fn ask(tone: &mut Tone, request: u64, argument: u64) {
    if request == KIOCSOUND { tone.sound(argument as u32) } else { tone.timed(argument as u32) }
}

/// An open `/dev/sound`, shared by dup and fork.
pub struct File(Arc<Voice>);

impl File {
    pub fn open(admission: Admission) -> Result<Arc<dyn IpcFile>, u64> {
        start()?;
        let no_memory = |_| ENOMEM as u64;
        let voice = Arc::try_new(Voice {
            samples: SpinLock::new(mixer::Voice::new()),
            writers: Arc::try_new(WaitQueue::new()).map_err(no_memory)?,
            admission,
        })
        .map_err(no_memory)?;
        let file = Arc::try_new(Self(voice.clone())).map_err(no_memory)?;
        match VOICES.lock().iter_mut().find(|slot| slot.is_none()) {
            Some(slot) => *slot = Some(voice),
            None => return Err(EBUSY as u64),
        }
        Ok(file)
    }

    pub fn ioctl(&self, request: u64, argument: u64) -> Result<u64, u64> {
        if !matches!(request, KIOCSOUND | KDMKTONE) {
            return Err(ENOTTY as u64);
        }
        let mut samples = self.0.samples.lock();
        // Read under the lock: a new owner of the seat first ends the admission
        // and the player then clears the voice.
        if !self.0.admission.holds() {
            return Err(EPERM as u64);
        }
        ask(&mut samples.tone, request, argument);
        let drained = samples.drained();
        drop(samples);
        if drained {
            // It took back a tone that nothing was mixed of yet, so no period
            // will tell those who wait for its end.
            self.0.writers.notify_all();
        }
        play_on();
        Ok(0)
    }

    /// Wait until `done` or the voice is taken back.
    fn until(&self, done: impl Fn(&mixer::Voice) -> bool) -> Result<(), u64> {
        let ready = || !self.0.admission.holds() || done(&self.0.samples.lock());
        while !ready() {
            match park::wait(&self.0.writers, ready, None, WaitMode::Interruptible) {
                Ok(WaitEnd::Interrupted(errno)) => return Err(errno as u64),
                Ok(WaitEnd::NoMemory) => return Err(ENOMEM as u64),
                Ok(WaitEnd::Killed) | Err(_) => return Err(EINTR as u64),
                Ok(_) => {}
            }
        }
        Ok(())
    }
}

impl core::fmt::Debug for File {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("Sound")
    }
}

impl Drop for File {
    /// The samples end here. A tone still fades, as the console's, so that a
    /// beep whose program ends with it does not click.
    fn drop(&mut self) {
        let voice = VOICES
            .lock()
            .iter_mut()
            .find(|slot| slot.as_ref().is_some_and(|voice| Arc::ptr_eq(voice, &self.0)))
            .and_then(Option::take);
        drop(voice);
        let mut tone = core::mem::replace(&mut self.0.samples.lock().tone, Tone::new());
        tone.sound(0);
        let mut console = CONSOLE.lock();
        if !console.sounding() {
            *console = tone;
        }
    }
}

impl IpcFile for File {
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }

    fn fill_stat(&self, st: &mut crate::syscall::fs::Stat) {
        let device = crate::fs::devfs::DeviceType::Sound;
        if let Some(node) = crate::fs::devfs::lookup_by_inode(device.inode()) {
            crate::syscall::fs::fill_device_stat(st, device, node.rdev());
        }
    }

    fn poll_events(&self) -> i16 {
        if self.0.samples.lock().room() != 0 || !self.0.admission.holds() { POLLOUT } else { 0 }
    }

    fn poll_queue(&self) -> Option<Arc<WaitQueue>> {
        Some(self.0.writers.clone())
    }

    fn changes(&self) -> Option<(u64, u64)> {
        Some((0, self.0.samples.lock().taken()))
    }

    fn write_buffer_size(&self, requested: usize) -> usize {
        requested.min(MAX_WRITE)
    }

    fn write(&self, bytes: &[u8], append: bool) -> Result<u64, u64> {
        self.write_with_status(bytes, append, false)
    }

    /// Queue whole frames: all of them, waiting for room, or with O_NONBLOCK
    /// those that fit.
    fn write_with_status(&self, bytes: &[u8], _append: bool, nonblocking: bool) -> Result<u64, u64> {
        if bytes.len() % mixer::FRAME != 0 {
            return Err(EINVAL as u64);
        }
        let mut written = 0;
        while written < bytes.len() {
            {
                let mut samples = self.0.samples.lock();
                // As in `ioctl`.
                if !self.0.admission.holds() {
                    return Err(EPERM as u64);
                }
                written += samples.push(&bytes[written..]);
            }
            play_on();
            if written < bytes.len() {
                let waited = if nonblocking { Err(EAGAIN as u64) } else { self.until(|voice| voice.room() != 0) };
                match waited {
                    Err(_) if written != 0 => break,
                    waited => waited?,
                }
            }
        }
        Ok(written as u64)
    }

    /// Wait until all that was written has gone to the device.
    fn sync(&self) -> Result<(), u64> {
        self.until(mixer::Voice::drained)
    }
}
