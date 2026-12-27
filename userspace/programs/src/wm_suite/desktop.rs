//! The case controls processes and observes scanout; bwm alone places, routes and composes.
use super::protocol::*;
use breengel::tree::Tree;
use breenix_suite::suite::{case_ms_left, check, spawn, CaseResult, Run};
use libbreenix::types::{Fd, Pid};
use libbreenix::{gpu, graphics, io, process, signal, time, window};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use window::abi::{self, Plain};

pub fn now() -> u64 {
    time::now_monotonic().map_or(0, |v| v.as_nanos() as u64)
}
pub fn pause() {
    let _ = time::sleep_ms(5);
}
pub fn until(
    ms: u64,
    what: &str,
    test: impl FnMut() -> Result<bool, String>,
) -> Result<(), String> {
    until_from(now(), ms, what, test)
}
pub fn until_from(
    begin: u64,
    ms: u64,
    what: &str,
    mut test: impl FnMut() -> Result<bool, String>,
) -> Result<(), String> {
    let end = begin + ms * 1_000_000;
    loop {
        if test()? {
            return Ok(());
        }
        if now() >= end || case_ms_left() < 200 {
            return Err(format!("{what}: no acknowledgment within {ms} ms"));
        }
        pause();
    }
}

pub struct Child {
    pub pid: i32,
    reaped: bool,
    pub reap_ns: u64,
}
impl Child {
    pub fn signal(&self, sig: i32) -> Result<(), String> {
        signal::kill(self.pid, sig).map_err(|e| e.to_string())
    }
    pub fn freeze(&self) -> Result<(), String> {
        self.signal(signal::SIGSTOP)?;
        until(
            1000,
            "owned client stopped before retained-frame observation",
            || {
                let mut status = 0;
                let pid =
                    process::waitpid(self.pid, &mut status, process::WNOHANG | process::WUNTRACED)
                        .map_err(|e| e.to_string())?;
                if pid.raw() == 0 {
                    return Ok(false);
                }
                if status & 0xff != 0x7f || (status >> 8) & 0xff != signal::SIGSTOP {
                    return Err(format!("client did not stop: wait status {status}"));
                }
                Ok(true)
            },
        )
    }
    pub fn status(&mut self) -> Result<Option<i32>, String> {
        if self.reaped {
            return Err("child already reaped".into());
        }
        let mut status = 0;
        let p =
            process::waitpid(self.pid, &mut status, process::WNOHANG).map_err(|e| e.to_string())?;
        if p.raw() == 0 {
            Ok(None)
        } else {
            self.reaped = true;
            Ok(Some(status))
        }
    }
    pub fn stop(&mut self) -> Result<i32, String> {
        self.signal(signal::SIGKILL)?;
        let returned_ns = now();
        let mut result = None;
        let waited = until(500, "reap owned process", || {
            result = self.status()?;
            Ok(result.is_some())
        });
        let wait_returned_ns = now();
        self.reap_ns = wait_returned_ns.saturating_sub(returned_ns);
        elapsed("reap", self.reap_ns, 500_000_000);
        waited?;
        let status = result.unwrap();
        if status & 127 != signal::SIGKILL {
            return Err(format!(
                "owned process did not die from requested SIGKILL: wait status {status}"
            ));
        }
        Ok(status)
    }
}

impl From<Pid> for Child {
    fn from(pid: Pid) -> Self {
        Self {
            pid: pid.raw() as i32,
            reaped: false,
            reap_ns: 0,
        }
    }
}
impl Drop for Child {
    fn drop(&mut self) {
        if !self.reaped {
            let _ = signal::kill(self.pid, signal::SIGKILL);
            let mut status = 0;
            let _ = process::waitpid(self.pid, &mut status, 0);
        }
    }
}

pub struct Client {
    pub child: Child,
    commands: File,
    replies: File,
    pub id: u64,
    pub commit: u64,
    pub commit_ns: u64,
    pub handling_commit: u64,
    pub width: u32,
    pub height: u32,
    pub seed: u32,
    pub events: Vec<abi::WindowEvent>,
}
fn read_n(file: &mut File, bytes: &mut [u8]) -> Result<(), String> {
    let began = now();
    let end = began + 2_000_000_000;
    let mut done = 0;
    while done < bytes.len() {
        let at = now();
        let left = case_ms_left();
        if at >= end || left < 200 {
            let cause = if left < 200 { "case deadline" } else { "reply deadline" };
            return Err(format!(
                "wm-client {cause} waited_ms={} case_left_ms={left} bytes={done}/{}",
                (at - began) / 1_000_000, bytes.len(),
            ));
        }
        let mut fds = [io::PollFd {
            fd: file.as_raw_fd(),
            events: 1,
            revents: 0,
        }];
        io::poll(&mut fds, 10).map_err(|e| e.to_string())?;
        if fds[0].revents == 0 {
            continue;
        }
        match file.read(&mut bytes[done..]) {
            Ok(0) => {
                return Err(
                    "wm-client closed its reply pipe; its operation failed or it crashed".into(),
                )
            }
            Ok(n) => done += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(format!("wm-client reply: {e}")),
        }
    }
    Ok(())
}
impl Client {
    pub fn start(seed: u32) -> Result<Self, String> {
        Self::start_mode(seed, 0)
    }
    pub fn unregistered(seed: u32) -> Result<Self, String> {
        Self::start_mode(seed, 2)
    }
    /// A registered client that runs as `uid`:`gid` with no other groups.
    pub fn start_as(seed: u32, uid: u32, gid: u32) -> Result<Self, String> {
        Self::start_with(seed, 0, Some((uid, gid)))
    }
    fn start_mode(seed: u32, flags: u32) -> Result<Self, String> {
        Self::start_with(seed, flags, None)
    }
    fn start_with(seed: u32, flags: u32, identity: Option<(u32, u32)>) -> Result<Self, String> {
        const PROGRAM: &[u8] = b"/usr/libexec/breenix/wm-client_test\0";
        const ARGV: &[&[u8]] = &[b"wm-client_test\0"];
        let (cr, cw) = io::pipe().map_err(|e| e.to_string())?;
        let (rr, rw) = io::pipe().map_err(|e| e.to_string())?;
        let keep = [(cr, Fd::from_raw(3)), (rw, Fd::from_raw(4))];
        let pid = match identity {
            None => spawn(&keep, Run::Exec(PROGRAM, ARGV)),
            Some((uid, gid)) => spawn(&keep, Run::Call(&mut || {
                if bu_sys::accounts::session::take_identity("the client's account", uid, gid, &[]).is_err() {
                    return 126;
                }
                let argv = [ARGV[0].as_ptr(), core::ptr::null()];
                let _ = process::execv(PROGRAM, argv.as_ptr());
                127
            })),
        };
        let _ = (io::close(cr), io::close(rw));
        let pid = match pid {
            Ok(p) => p,
            Err(e) => {
                let _ = (io::close(cw), io::close(rr));
                return Err(e.to_string());
            }
        };
        // SAFETY: these pipe descriptors have one owner in this process.
        let (commands, replies) = unsafe {
            (
                File::from_raw_fd(cw.raw() as i32),
                File::from_raw_fd(rr.raw() as i32),
            )
        };
        let mut client = Self {
            child: pid.into(),
            commands,
            replies,
            id: 0,
            commit: 0,
            commit_ns: 0,
            handling_commit: 0,
            width: 0,
            height: 0,
            seed,
            events: Vec::new(),
        };
        client.command(SNAPSHOT, seed, flags)?;
        Ok(client)
    }
    pub fn send(&mut self, op: u32, a: u32, b: u32) -> Result<(), String> {
        let mut command = [0; COMMAND_SIZE];
        for (offset, v) in [(0, op), (4, a), (8, b)] {
            command[offset..offset + 4].copy_from_slice(&v.to_le_bytes());
        }
        self.commands
            .write_all(&command)
            .map_err(|e| format!("wm-client command: {e}"))
    }
    pub fn command(&mut self, op: u32, a: u32, b: u32) -> Result<(), String> {
        self.send(op, a, b)?;
        let mut h = [0; RESPONSE_SIZE];
        read_n(&mut self.replies, &mut h)?;
        if quad(&h, 0) == u64::MAX {
            let n = word(&h, 16) as usize;
            if n > 1024 {
                return Err("oversize client error".into());
            }
            let mut text = vec![0; n];
            read_n(&mut self.replies, &mut text)?;
            return Err(format!("wm-client: {}", String::from_utf8_lossy(&text)));
        }
        self.id = quad(&h, 0);
        self.commit = quad(&h, 8);
        self.commit_ns = quad(&h, 32);
        self.handling_commit = quad(&h, 40);
        self.width = word(&h, 16);
        self.height = word(&h, 20);
        self.seed = word(&h, 24);
        let n = word(&h, 28) as usize;
        if n > 8192 {
            return Err("client reply event count exceeds its bound".into());
        }
        self.events = vec![abi::WindowEvent::ZERO; n];
        // SAFETY: WindowEvent is plain data, initialized before the read, and exactly 320 bytes.
        let bytes = unsafe {
            core::slice::from_raw_parts_mut(self.events.as_mut_ptr().cast::<u8>(), n * 320)
        };
        read_n(&mut self.replies, bytes)
    }
    pub fn snapshot(&mut self) -> Result<(), String> {
        self.command(SNAPSHOT, 0, 0)
    }
    pub fn clear(&mut self) -> Result<(), String> {
        self.command(CLEAR_EVENTS, 0, 0)
    }
    /// Commit the same pixels after observing bwm's published registry change.
    pub fn barrier(&self) -> Result<u64, String> {
        let mut commands = self.commands.try_clone().map_err(|e| e.to_string())?;
        let mut replies = self.replies.try_clone().map_err(|e| e.to_string())?;
        let mut bytes = [0; COMMAND_SIZE];
        bytes[..4].copy_from_slice(&PAINT.to_le_bytes());
        bytes[4..8].copy_from_slice(&self.seed.to_le_bytes());
        commands.write_all(&bytes).map_err(|e| e.to_string())?;
        let mut h = [0; RESPONSE_SIZE];
        read_n(&mut replies, &mut h)?;
        if quad(&h, 0) != self.id {
            return Err("client barrier failed or named another window".into());
        }
        let count = word(&h, 28) as usize;
        if count > 8192 {
            return Err("barrier event reply exceeds bound".into());
        }
        let mut events = vec![0; count * 320];
        read_n(&mut replies, &mut events)?;
        Ok(quad(&h, 8))
    }
    pub fn clipboard(&mut self, set: bool, text: &[u8]) -> Result<(i32, u64, Vec<u8>), String> {
        self.send(if set { CLIP_SET } else { CLIP_GET }, text.len() as u32, 0)?;
        self.commands
            .write_all(text)
            .map_err(|e| format!("clipboard client command: {e}"))?;
        let mut header = [0; 16];
        read_n(&mut self.replies, &mut header)?;
        let status = i32::from_le_bytes(header[..4].try_into().unwrap());
        let n = word(&header, 4) as usize;
        if n > 16 * 1024 * 1024 {
            return Err("clipboard reply exceeds 16 MiB".into());
        }
        let mut text = vec![0; n];
        read_n(&mut self.replies, &mut text)?;
        Ok((status, quad(&header, 8), text))
    }
    pub fn info(&self) -> Result<abi::WinInfo, String> {
        listed()?
            .into_iter()
            .find(|w| w.id == self.id)
            .ok_or_else(|| format!("client window {} is absent from LIST", self.id))
    }
    pub fn await_event(
        &mut self,
        description: &str,
        test: impl Fn(&abi::WindowEvent) -> bool,
    ) -> Result<abi::WindowEvent, String> {
        let mut found = None;
        until(1000, description, || {
            self.snapshot()?;
            found = self.events.iter().find(|e| test(e)).copied();
            Ok(found.is_some())
        })
        .map_err(|e| format!("{description}: {e}"))?;
        let event = found.unwrap();
        Ok(event)
    }
}

pub fn listed() -> Result<Vec<abi::WinInfo>, String> {
    let mut out = vec![abi::WinInfo::ZERO; 256];
    let n = window::list(&mut out).map_err(|e| format!("LIST: {e}"))?;
    if n > out.len() {
        return Err("registry exceeds observation capacity".into());
    }
    out.truncate(n);
    Ok(out)
}
pub fn quad(b: &[u8], p: usize) -> u64 {
    u64::from_le_bytes(b[p..p + 8].try_into().unwrap())
}

pub struct Screen {
    pub pixels: Vec<u8>,
    pub record: [u8; 1024],
    pub width: u32,
    pub height: u32,
}
impl Screen {
    pub fn read() -> Result<Self, String> {
        Self::read_kind(Some(window::ObservationKind::Composed))
    }
    // Before takeover the retained screen may be the kernel console. Accept
    // its plain observation and propagate failed captures to the caller.
    fn read_kind(required: Option<window::ObservationKind>) -> Result<Self, String> {
        let mode = gpu::current_mode().map_err(|e| format!("CURRENT_MODE: {e}"))?;
        let mut s = Self {
            pixels: vec![0; (mode.width * mode.height * 4) as usize],
            record: [0; 1024],
            width: mode.width,
            height: mode.height,
        };
        let mut r = abi::Readback::ZERO;
        r.dst = s.pixels.as_mut_ptr() as u64;
        r.dst_len = s.pixels.len() as u64;
        r.record = s.record.as_mut_ptr() as u64;
        r.record_len = 1024;
        window::readback(&mut r)
            .map_err(|e| format!("SCANOUT_READBACK: {e}, reason {}", r.reason))?;
        let kind = required.unwrap_or_else(|| if word(&s.record, 24) == 3 {
            window::ObservationKind::Composed
        } else { window::ObservationKind::Plain });
        if !window::validate_scanout_observation(
            &s.record, s.width, s.height, kind,
        ) {
            return Err(format!("invalid scanout: backend={} flags={} context={} serial={} size={}x{} render={:x}/{:x} read={:x}/{:x} present={:x}",
                word(&s.record, 16), word(&s.record, 24), quad(&s.record, 64), s.serial(),
                word(&s.record, 40), word(&s.record, 44), word(&s.record, 112), word(&s.record, 116),
                word(&s.record, 128), word(&s.record, 132), word(&s.record, 192)));
        }
        Ok(s)
    }
    pub fn serial(&self) -> u64 {
        quad(&self.record, 176)
    }
    pub fn contains(&self, id: u64, commit: u64) -> bool {
        let n = word(&self.record, 196) as usize;
        n <= 16
            && (0..n).any(|i| {
                quad(&self.record, 200 + i * 32) == id && quad(&self.record, 208 + i * 32) >= commit
            })
    }
    pub fn pixel(&self, x: i32, y: i32) -> Result<u32, String> {
        if x < 0 || y < 0 || x as u32 >= self.width || y as u32 >= self.height {
            return Err(format!("screen coordinate outside mode: {x},{y}"));
        }
        let at = ((y as u32 * self.width + x as u32) * 4) as usize;
        Ok(word(&self.pixels, at) | 0xff00_0000)
    }
    /// Compare the client's content, where bwm reports it exposed, with its quadrant pattern.
    /// The desktop tree says where the content is and what covers it: other windows and their
    /// shadows, the app bar, the pointer, and the squares the frame's rounded corners cut.
    pub fn client(&self, c: &Client, tree: &Tree) -> CaseResult {
        let w = c.info()?;
        check(
            self.contains(c.id, c.commit),
            &format!(
                "device observation does not list client {} commit {}",
                c.id, c.commit
            ),
        )?;
        let content = tree.children.iter().find(|n| n.key == format!("content-{}", c.id))
            .ok_or_else(|| format!("desktop tree lacks content-{}", c.id))?;
        let placed = [i64::from(w.x), i64::from(w.y), i64::from(c.width), i64::from(c.height)];
        check(content.bounds == placed, &format!(
            "desktop tree content-{} {:?}, LIST and the client's buffer {placed:?}", c.id, content.bounds))?;
        let frame = libpixcheck::Frame::new(&self.pixels, self.width as usize, self.height as usize,
            self.width as usize * 4, libpixcheck::Format::Bgrx).map_err(|e| format!("screen frame: {e:?}"))?;
        let (half_w, half_h) = (c.width as usize / 2, c.height as usize / 2);
        let seed = c.seed as usize;
        libuitest::desktop::client_pixels(tree, c.id, frame, |x, y| {
            let q = usize::from(x >= half_w) + 2 * usize::from(y >= half_h);
            [((seed * 17 + q * 97) % 256) as u8, ((seed * 71 + q * 43) % 256) as u8,
                ((seed * 37 + q * 61) % 256) as u8, 255]
        }).map(|_| ()).map_err(|e| format!("bwm client {}: {e}", c.id).into())
    }
}

struct StartupTrace(std::path::PathBuf);
impl StartupTrace {
    fn new() -> Result<Self, String> {
        let path = std::path::PathBuf::from(format!("/tmp/wm-startup-{}", libuitest::startup::now()));
        std::fs::create_dir(&path).map_err(|e| format!("startup trace directory: {e}"))?;
        Ok(Self(path))
    }
    fn failure(&self) {
        let Ok(entries) = std::fs::read_dir(&self.0) else { return };
        for entry in entries.flatten().take(8) {
            let Ok(trace) = libuitest::startup::Trace::open(&entry.path()) else { continue };
            let phases = trace.snapshot();
            let begin = phases.iter().filter(|(_, ns)| *ns != 0).map(|(_, ns)| *ns).min().unwrap_or(0);
            for (phase, ns) in phases.into_iter().filter(|(_, ns)| *ns != 0) {
                failure_diagnostic("startup", &format!("pid={} phase={phase} ns={ns} elapsed_us={}", entry.file_name().to_string_lossy(), ns.saturating_sub(begin) / 1000));
            }
        }
    }
}
impl Drop for StartupTrace {
    fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
}

pub struct Desktop {
    pub wm: Child,
    log: File,
    pub width: u32,
    pub height: u32,
    pub scale: i32,
    startup: StartupTrace,
    /// bwm's desktop tree, attached when a case first asks where something is.
    reader: std::cell::OnceCell<DesktopTree>,
    /// The case took its end picture early, before it restored what it changed.
    pictured: bool,
}

impl Desktop {
    /// Take the case's end picture of the desktop now. Only the `reference` cases have screen
    /// checkpoints; in another case the call returns at once (`suite_screen::configured`).
    pub fn picture(&mut self) {
        breenix_suite::suite::screen_before_helper_drop();
        self.pictured = true;
    }
}
impl Drop for Desktop {
    // The end picture is of the live desktop, so it is taken before bwm is stopped.
    fn drop(&mut self) {
        if !self.pictured { breenix_suite::suite::screen_before_helper_drop(); }
    }
}

/// Take away the `/run/bwm` of another account. bdm makes it for its login screen or
/// session, and a case that ran `init desktop` ends by killing bdm, so it stays; root's
/// bwm rightly refuses it, and would run without its display and clipboard sockets.
fn root_runtime_dir() -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    const DIR: &str = "/run/bwm";
    match std::fs::symlink_metadata(DIR) {
        Ok(m) if m.is_dir() && m.uid() != 0 => std::fs::remove_dir_all(DIR).map_err(|e| format!("remove {DIR}: {e}")),
        _ => Ok(()),
    }
}

/// The cleared black that scanout holds before bwm draws the top bar.
const CLEARED: u32 = 0xff00_0000;
/// Where a case rests the pointer: clear of the cascade's first windows and of both bars.
pub fn rest(d: &Desktop) -> (u32, u32) {
    (d.width - 40, d.height - 100)
}

// Retain the last observation without printing or formatting on a successful poll.
// A failed wait reports both readback refusal and the last completed binding.
#[derive(Default)]
struct WaitObservation {
    error: Option<String>,
    record: Option<[u8; 1024]>,
    pixel: Option<u32>,
}

/// Compact case timing, emitted only after the measured interval has ended.
/// Nanoseconds become milliseconds with microsecond precision, rounded upward
/// for elapsed time and downward for the deadline so reporting cannot add margin.
pub fn elapsed(wait: &str, ns: u64, deadline_ns: u64) {
    use std::io::Write;
    let Some(case) = breenix_suite::suite::running_case() else { return };
    let us = ns.div_ceil(1000);
    let deadline_us = deadline_ns / 1000;
    let record = format!("VALUE wm-elapsed {case} {wait} {}.{:03} {}.{:03}\n",
        us / 1000, us % 1000, deadline_us / 1000, deadline_us % 1000);
    if let Ok(mut evidence) = std::fs::OpenOptions::new().write(true).open("/dev/screen-evidence") {
        let _ = evidence.write_all(record.as_bytes());
    }
}

/// Failure records bypass the case verdict's short message field.
pub fn failure_diagnostic(label: &str, text: &str) {
    use std::io::Write;
    use std::sync::atomic::{AtomicUsize, Ordering};
    // Each case runs in its own child. Reserve 1 KiB of the 2 KiB serial
    // budget for compact elapsed reports, including waits that end in failure.
    static BYTES: AtomicUsize = AtomicUsize::new(0);
    let label: String = label.chars().take(32).collect();
    let Ok(mut evidence) = std::fs::OpenOptions::new().write(true).open("/dev/screen-evidence") else { return };
    for line in text.lines() {
        let chunk: String = line.chars().take(160).collect();
        let record = format!("VALUE wm-{label} {chunk}\n");
        if BYTES.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n|
            n.checked_add(record.len()).filter(|&total| total <= 1024)).is_err() { return; }
        let _ = evidence.write_all(record.as_bytes());
    }
}

impl WaitObservation {

    fn read(&mut self) -> Result<Screen, String> {
        let result = Screen::read();
        match result {
            Ok(s) => {
                self.record = Some(s.record);
                self.pixel = s.pixel(s.width as i32 / 2, 1).ok();
                Ok(s)
            }
            Err(e) => {
                self.error = Some(e.clone());
                Err(e)
            }
        }
    }
    fn failure(&self) -> String {
        let binding = self.record.as_ref().map(|r| {
            let clients: Vec<_> = (0..(word(r, 196) as usize).min(16))
                .map(|i| (quad(r, 200 + i * 32), quad(r, 208 + i * 32)))
                .collect();
            format!("context={} serial={} flags={} pixel={:?} clients={clients:?}",
                quad(r, 64), quad(r, 176), word(r, 24), self.pixel)
        });
        format!("last completed={binding:?}\nlast readback error={:?}", self.error)
    }
}
impl Desktop {

    pub fn start() -> Result<Self, String> {
        Self::launch(false)
    }
    pub fn launch(supervised: bool) -> Result<Self, String> {
        let previous_serial = Screen::read_kind(None)?.serial();
        graphics::take_over_display().map_err(|e| format!("session display: {e}"))?;
        let startup = StartupTrace::new()?;
        let (r, w) = io::pipe2(io::status_flags::O_NONBLOCK).map_err(|e| e.to_string())?;
        let previous_trace = std::env::var_os("BREENIX_STARTUP_TRACE_DIR");
        std::env::set_var("BREENIX_STARTUP_TRACE_DIR", &startup.0);
        let pid = if supervised {
            spawn(
                &[(w, Fd::STDOUT), (w, Fd::STDERR)],
                Run::Exec(b"/sbin/init\0", &[b"init\0", b"desktop\0"]),
            )
        } else {
            root_runtime_dir()?;
            spawn(
                &[(w, Fd::STDOUT), (w, Fd::STDERR)],
                Run::Exec(b"/usr/bin/bwm\0", &[b"bwm\0"]),
            )
        };
        match previous_trace {
            Some(value) => std::env::set_var("BREENIX_STARTUP_TRACE_DIR", value),
            None => std::env::remove_var("BREENIX_STARTUP_TRACE_DIR"),
        }
        let _ = io::close(w);
        let pid = match pid {
            Ok(p) => p,
            Err(e) => {
                let _ = io::close(r);
                return Err(e.to_string());
            }
        };
        let mode = gpu::current_mode().map_err(|e| format!("display mode: {e}"))?;
        // SAFETY: the log's read end is owned only by this File.
        let log = unsafe { File::from_raw_fd(r.raw() as i32) };
        let mut d = Self {
            wm: pid.into(),
            log,
            width: mode.width,
            height: mode.height,
            scale: mode.scale as i32,
            startup,
            reader: std::cell::OnceCell::new(),
            pictured: false,
        };
        let mut observation = WaitObservation::default();
        let ready = until(4000, "bwm first completed desktop", || {
            if let Some(status) = d.wm.status()? {
                return Err(format!(
                    "desktop process exited with wait status {status}; {}",
                    d.output()
                ));
            }
            Ok(observation.read().is_ok_and(|s| {
                // read() validates Composed flags=3. Native readback contexts
                // name a shared channel, so freshness comes from composition.
                s.serial() > previous_serial
                    && s.pixel(d.width as i32 / 2, 1).ok().is_some_and(|top| top != CLEARED)
            }))
        });
        ready.map_err(|e| {
            let detail = format!("{}; previous serial={previous_serial}; {}", observation.failure(), d.output());
            failure_diagnostic("ready", &detail);
            d.startup.failure();
            format!("{e}; {detail}")
        })?;
        if supervised {
            let mut observation = WaitObservation::default();
            let mut observed_windows = Vec::new();
            let initial = until(
                2000,
                "init desktop's initial client reached scanout",
                || {
                    let windows = listed()?;
                    observed_windows = windows.iter().map(|w| (w.id, w.commit_id)).collect();
                    let s = match observation.read() {
                        Ok(s) => s,
                        Err(_) => return Ok(false),
                    };
                    Ok(windows
                        .iter()
                        .any(|w| w.commit_id != 0 && s.contains(w.id, w.commit_id)))
                },
            );
            initial.map_err(|e| {
                let detail = format!("windows={observed_windows:?}; {}; {}", observation.failure(), d.output());
                failure_diagnostic("initial-client", &detail);
                format!("{e}; {detail}")
            })?;
        }
        Ok(d)
    }
    pub fn output(&mut self) -> String {
        let mut out = Vec::new();
        let mut b = [0; 4096];
        while out.len() < 65536 {
            match self.log.read(&mut b) {
                Ok(0) | Err(_) => break,
                Ok(n) => out.extend_from_slice(&b[..n]),
            }
        }
        String::from_utf8_lossy(&out).replace(['\n', '\r'], " ")
    }
    /// bwm's desktop tree at its current scene. The first call attaches the reader and then
    /// rests the pointer, because bwm publishes only at the end of a turn after attachment.
    pub fn tree(&self) -> Result<Tree, String> {
        if self.reader.get().is_none() {
            let _ = self.reader.set(DesktopTree::open()?);
            let (x, y) = rest(self);
            for x in [x - 1, x] {
                breenix_suite::suite::hostpointer_acked(x, y, self.width, self.height, 0, 0)?;
            }
        }
        self.reader.get().ok_or("desktop tree reader missing")?.read()
    }
    /// The middle of a desktop part's largest exposed rectangle (`close-7`, `title-7`, `app-7`).
    pub fn point(&self, key: &str) -> Result<(i32, i32), String> {
        libuitest::desktop::desktop_point(&self.tree()?, key)
    }
    /// Show `c`'s committed frame and check its pixels.
    pub fn client(&mut self, c: &Client) -> CaseResult {
        let s = self.shown(c)?;
        s.client(c, &self.tree()?)
    }
    pub fn shown(&mut self, c: &Client) -> Result<Screen, String> {
        self.shown_after(c, c.commit)
    }
    pub fn shown_after(&mut self, c: &Client, commit: u64) -> Result<Screen, String> {
        let mut result = None;
        let mut observation = WaitObservation::default();
        let observed = until(
            2000,
            &format!("bwm composite of client {} commit {}", c.id, commit),
            || {
                if let Some(status) = self.wm.status()? {
                    return Err(format!(
                        "desktop died, wait status {status}; {}",
                        self.output()
                    ));
                }
                match observation.read() {
                    Ok(s) if s.contains(c.id, commit) => {
                        result = Some(s);
                        Ok(true)
                    }
                    _ => Ok(false),
                }
            },
        );
        observed.map_err(|e| {
            let detail = format!("{}; {}", observation.failure(), self.output());
            if let Ok(counters) = std::fs::read_to_string("/proc/trace/counters") {
                for line in counters.lines().filter(|line| line.contains("gpu_wait_") || line.contains("gpu_read_") || line.contains("gpu_irq_masked") || line.contains("GPU_MASKED")) {
                    failure_diagnostic("kernel-readback", line);
                }
            }
            self.startup.failure();
            failure_diagnostic("shown", &format!("{e}; {detail}"));
            format!("{e}; {detail}")
        })?;
        Ok(result.unwrap())
    }
    pub fn pointer(&self, x: i32, y: i32, buttons: u32, wheel: i32) -> Result<(), String> {
        check(
            x >= 0 && y >= 0 && x < self.width as i32 && y < self.height as i32,
            "pointer outside screen",
        )
        .map_err(|e| format!("{e:?}"))?;
        breenix_suite::suite::hostpointer(
            x as u32,
            y as u32,
            self.width,
            self.height,
            buttons,
            wheel,
        )
        .map(|_| ())
    }
    pub fn click(&self, x: i32, y: i32) -> Result<(), String> {
        self.pointer(x, y, 1, 0)?;
        time::sleep_ms(100).map_err(|e| e.to_string())?;
        self.pointer(x, y, 0, 0)?;
        time::sleep_ms(100).map_err(|e| e.to_string())
    }
    pub fn focus(&mut self, c: &mut Client) -> Result<(), String> {
        until(2000, "bwm assigned client geometry", || {
            let w = c.info()?;
            Ok(w.x > 0 && w.y > 0)
        })?;
        c.clear()?;
        let w = c.info()?;
        let (x, y) = ((w.x + 20) as u32, (w.y + 20) as u32);
        breenix_suite::suite::hostpointer_acked(x, y, self.width, self.height, 1, 0)?;
        breenix_suite::suite::hostpointer_acked(x, y, self.width, self.height, 0, 0)?;
        let begin = now();
        let press = c.await_event("positive click delivery to target client", |e| {
            e.kind == abi::event_kind::POINTER_BUTTON && e.pressed == 1
        });
        elapsed("positive-click", now().saturating_sub(begin), 1_000_000_000);
        let press = press?;
        let begin = now();
        let released = c.await_event("focus click release delivery to target client", |e| {
            e.kind == abi::event_kind::POINTER_BUTTON
                && e.pressed == 0
                && e.button == press.button
                && e.serial > press.serial
        });
        elapsed("click-release", now().saturating_sub(begin), 1_000_000_000);
        released?;
        Ok(())
    }
}

/// The display case owns this configuration tree, including on failure.
pub struct DisplayConfig(pub std::path::PathBuf);
impl DisplayConfig {
    pub fn new() -> Result<Self, String> {
        let root = std::path::PathBuf::from(format!("/tmp/wm-display-{}-{}",
            std::process::id(), now()));
        std::fs::create_dir(&root).map_err(|e| e.to_string())?;
        let owned = Self(root);
        std::fs::create_dir(owned.0.join("etc")).map_err(|e| e.to_string())?;
        std::fs::write(owned.0.join("etc/bwm.conf"), "clock.visible=false\n").map_err(|e| e.to_string())?;
        Ok(owned)
    }
    pub fn start(&self) -> Result<Desktop, String> {
        let previous = std::env::var_os("BREENIX_CONFIG_ROOT");
        std::env::set_var("BREENIX_CONFIG_ROOT", &self.0);
        let desktop = Desktop::start();
        match previous {
            Some(value) => std::env::set_var("BREENIX_CONFIG_ROOT", value),
            None => std::env::remove_var("BREENIX_CONFIG_ROOT"),
        }
        desktop
    }
    pub fn settings(&self) -> Result<String, String> {
        std::fs::read_to_string(self.0.join("etc/bwm.conf")).map_err(|e| e.to_string())
    }
}
impl Drop for DisplayConfig {
    fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
}

/// Passive reader of bwm's scene-stamped mechanical desktop projection.
pub struct DesktopTree(abi::MapTree);
impl DesktopTree {
    pub fn open() -> Result<Self, String> {
        let mut mapping = abi::MapTree::default();
        window::call(abi::op::MAP_TREE, &mut mapping).map_err(|e| e.to_string())?;
        Ok(Self(mapping))
    }
    pub fn read(&self) -> Result<breengel::tree::Tree, String> {
        let mut result = None;
        until(10_000, "desktop tree at current scene", || {
            let mut before = abi::CompositorStatus::default();
            window::call(abi::op::COMPOSITOR_STATUS, &mut before).map_err(|e| e.to_string())?;
            // SAFETY: this reader owns the coherent mapping until Drop.
            let tree = unsafe { breengel::tree_page::Page::from_mapping(
                self.0.addr as *mut u8, self.0.len as usize)? }.snapshot()?;
            let mut after = abi::CompositorStatus::default();
            window::call(abi::op::COMPOSITOR_STATUS, &mut after).map_err(|e| e.to_string())?;
            if before.claim_epoch == after.claim_epoch && before.scene_version == after.scene_version {
                result = tree.filter(|t| t.root.value["scene_version"].as_u64() == Some(after.scene_version));
            }
            Ok(result.is_some())
        })?;
        Ok(result.unwrap())
    }
}
impl Drop for DesktopTree {
    fn drop(&mut self) {
        let _ = libbreenix::memory::munmap(self.0.addr as *mut u8, self.0.len as usize);
    }
}

pub fn display_request(command: &str) -> Result<String, String> {
    use std::os::unix::net::UnixStream;
    let mut stream = UnixStream::connect("/run/bwm/display").map_err(|e| e.to_string())?;
    stream.write_all(format!("{command}\n").as_bytes()).map_err(|e| e.to_string())?;
    stream.set_nonblocking(true).map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    until(10_000, "display command reply", || {
        let mut buffer = [0; 512];
        match stream.read(&mut buffer) {
            Ok(0) => return Err("display socket closed without a complete reply".into()),
            Ok(n) => bytes.extend_from_slice(&buffer[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(false),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => return Ok(false),
            Err(e) => return Err(e.to_string()),
        }
        if bytes.len() > 512 { return Err("display reply exceeds protocol bound".into()); }
        Ok(bytes.ends_with(b"\n"))
    })?;
    String::from_utf8(bytes).map_err(|e| e.to_string())
}

/// Retain the driver's live clock sample around the display case's switches.
pub fn display_clocks(phase: &str) -> CaseResult {
    let records = match std::fs::read_to_string("/proc/gt710-clocks") {
        Ok(records) => records,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("display clock receipt: {error}").into()),
    };
    let row = records.lines().find(|line| line.starts_with("GT710_CLOCK_SAMPLE_V1 "))
        .ok_or("display clock receipt absent")?;
    breenix_suite::suite::upload_diagnostic(
        "window-manager", &format!("display-clocks-{phase}"), row.as_bytes(),
    )?;
    Ok(())
}
