//! Effort-suite runner.
//!
//! A suite binary (`/sbin/suite-<id>`) declares its categories and cases as a static
//! table and calls [`Suite::run`]. The runner prints the suite's serial lines on
//! stdout, one per line, exactly:
//!
//! ```text
//! SUITE <id> START cases=<total>
//! SUITE <id> CASE <category>/<case> PASS ms=<n> [sha256=<64 lowercase hex>]
//! SUITE <id> CASE <category>/<case> FAIL ms=<n> [sha256=<64 lowercase hex>] msg=<short plain reason>
//! SUITE <id> CASE <category>/<case> SKIP msg=<why>
//! SUITE <id> DONE passed=<p> failed=<f> skipped=<s> total=<n>
//! ```
//!
//! The optional sha256 field appears only when a PASS or FAIL has a verified judged frame.
//!
//! The runner draws a benchmark-style panel on the framebuffer (libgfx's diagnostics panel,
//! scored) as the cases run. When every case has run it leaves the final panel up and
//! idles: a suite runs as PID 1 and never exits.
//!
//! A full run booted as PID 1, or a GUI subreaper, also prints its memory record ([`memory_record`]):
//! `SUITE <id> MEMORY before ...` before its first case, and once DONE is out and
//! its processes are reaped, `SUITE <id> MEMORY after ...` and
//! `SUITE <id> MEMORY reclaimed=PASS|FAIL ...`. A suite whose memory was not
//! reclaimed fails like one with a failing case.
//!
//! In a boot that runs several suites ([`sequence`]), the next suite replaces it as PID 1
//! instead.
//!
//! Each record is written with a single write that starts with a newline, so output
//! another writer left without one (the x86-64 scheduler's raw COM1 breadcrumbs, say)
//! never prefixes it.
//!
//! Each case runs in a forked child whose stdout and stderr go to `/dev/null`, so a
//! case cannot print a line that looks like one of the suite's own. A case that
//! crashes or runs past the suite's time limit is reported as a FAIL saying so, and
//! the suite goes on to the next case; so is a case that cannot be started in a child
//! at all, since running it in the suite's own process would lose that isolation.
//! A case can read how much of its limit is left with [`case_ms_left`], to bound its
//! own waits and fail with its own reason before it is killed.
//!
//! While it runs, a case may also report what it measures, for a reader to show live:
//! [`value`] prints `SUITE <id> VALUE <category>/<case> <name>=<number><unit>` with an
//! optional ` expect=<low>..<high><unit>`; [`wait_for`] prints
//! `SUITE <id> WAIT <category>/<case> until=<ms> for=<ms> result=<name>` as it starts a
//! wait, `until` in CLOCK_MONOTONIC milliseconds (the time since boot) and `result` the
//! VALUE that will say how the wait ended; and [`pulses`] prints
//! `SUITE <id> PULSES <category>/<case> every=<us> limit=<us> at=<us>,...`, the times a
//! periodic timer fired after it was armed. They are written, like the runner's own
//! lines, with one write that starts with a newline, through a copy of the suite's
//! stdout the case keeps (close-on-exec) when its own output goes to /dev/null. A case
//! process prints at most [`RECORDS_PER_CASE`] of them; the rest are dropped.
//!
//! The panel shows those records live: under the groups, a strip with the clocks
//! (CLOCK_MONOTONIC to the millisecond and CLOCK_REALTIME as wall time), a countdown
//! for the case's latest WAIT that snaps to the VALUE it names once the case reports
//! it, the case's latest VALUEs on gauges against the ranges they accept, and its
//! PULSES as a pulse train (libgfx's `diagnostics::draw_live`). The case sends each record to the runner as well, down a
//! pipe; the runner, not the case, redraws the strip about 15 times a second while it
//! waits for the case, so drawing never runs in the case's process or inside anything
//! it times. `/etc/breenix/suite-live` reading `off` turns the strip, and the pipe, off.
//!
//! A case that sets CLOCK_REALTIME must put it back. After every case the runner
//! checks: when CLOCK_REALTIME has moved more than [`REALTIME_SLACK_MS`] against
//! CLOCK_MONOTONIC since the case started, the runner sets it back and the case fails
//! saying so, whether it passed, failed or was killed.
//!
//! A suite runs as PID 1, so any process a case leaves behind is reparented to the
//! runner once the case ends. Before the next case starts, the runner kills every such
//! process with kill(-1, SIGKILL) and reaps it, whatever process group or session it
//! moved to, so no case sees another's processes. A case whose processes outlive
//! SIGKILL fails saying so.
//!
//! The manifest `docs/suites/<id>.json` lists the same categories and cases in the same
//! order, with the same titles; a host test (`tests/suite_manifests.rs`) checks it
//! against the `SUITE` table in the suite's source.
//!
//! This example is compile-checked on the host; running a suite requires Breenix.
//!
//! ```rust,no_run
//! use breenix_suite::suite::{case, category, check, suite, CaseResult, Suite};
//!
//! static SUITE: Suite = suite("smoke", "Smoke", &[
//!     category("process", "Process", &[
//!         case("getpid", "getpid returns a positive PID", getpid),
//!     ]),
//! ]);
//!
//! fn getpid() -> CaseResult {
//!     let pid = libbreenix::process::getpid()?;
//!     check(pid.raw() > 0, "getpid returned 0")
//! }
//!
//! fn main() { SUITE.run() }
//! ```

#[path = "suite_memory.rs"]
pub mod memory_record;
#[path = "suite_prerequisites.rs"]
pub mod prerequisites;
#[path = "suite_sequence.rs"]
pub mod sequence;
#[path = "suite_evidence_budget.rs"]
mod evidence_budget;
#[path = "suite_screen_upload.rs"]
mod screen_upload;
#[path = "suite_evidence.rs"]
mod evidence;
#[path = "suite_host_input.rs"]
mod host_input;
#[path = "suite_descendants.rs"]
pub mod descendants;
#[path = "suite_collection.rs"]
pub mod collection;
#[path = "suite_control.rs"]
pub mod control;
#[path = "suite_session.rs"]
pub mod session_runner;
#[path = "suite_config.rs"]
pub mod config;
pub use session_runner::take_session_control;


#[path = "suite_result.rs"]
pub mod result;

use core::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::OnceLock;
use std::fmt::Write as _;
use std::string::String;
use std::vec::Vec;

#[cfg(not(target_arch = "x86_64"))]
use libgfx_ref::diagnostics::{self, Check, CheckState, Group, Live, LiveArea, Panel, Pulses, Reading, Verdict};
use libgfx_ref::framebuf::FrameBuf;
#[cfg(target_arch = "x86_64")]
use libgfx::diagnostics::{self, Check, CheckState, Group, Live, LiveArea, Panel, Pulses, Reading, Verdict};
#[cfg(target_arch = "x86_64")]
#[path = "suite_gpu_panel.rs"]
mod gpu_panel;
#[cfg(target_arch = "x86_64")]
use gpu_panel::GpuPanel as PanelSurface;
#[cfg(not(target_arch = "x86_64"))]
type PanelSurface = FrameBuf;

use crate::error::Error;
pub use crate::suite_spawn::{spawn, Keep, Run};
pub use crate::suite_stage::{set_painter, DiffRef, Frame as StageFrame, Painter, PictureRef, SpotRef, ThumbRef};
pub use libbreenix::ui_clock;
use crate::fs;
use crate::io::{self, poll_events, status_flags, PollFd};
use crate::process::{self, ForkResult, WNOHANG};
use crate::signal::{self, SIGKILL};
use crate::types::{clock, Fd, Timespec};
use crate::{graphics, time};

/// Why a case did not pass.
#[derive(Debug)]
pub enum CaseError {
    /// The case ran and something was wrong.
    Fail(String),
    /// The case was not run, and why. No helper makes one: a case missing a
    /// prerequisite fails with it. The runner still reports this as a SKIP
    /// record, which suite acceptance rejects.
    Skip(String),
}

impl From<String> for CaseError {
    fn from(msg: String) -> Self { CaseError::Fail(msg) }
}

impl From<&str> for CaseError {
    fn from(msg: &str) -> Self { CaseError::Fail(String::from(msg)) }
}

impl From<Error> for CaseError {
    fn from(error: Error) -> Self { CaseError::Fail(std::format!("{error}")) }
}

/// A case passes by returning `Ok(())`. `?` turns a libbreenix error or a string into
/// a FAIL with that message.
pub type CaseResult = Result<(), CaseError>;

/// Fail the case with `msg`.
pub fn fail(msg: impl Into<String>) -> CaseResult { Err(CaseError::Fail(msg.into())) }

/// Pass if `condition` holds, otherwise fail with `msg`.
pub fn check(condition: bool, msg: &str) -> CaseResult {
    if condition { Ok(()) } else { fail(msg) }
}

/// Canonical pixels handed to the runner by a picture case, with their content hash.
/// The stage consumes this snapshot, never a later redraw of the case's surface.
#[derive(Clone)]
pub struct JudgedFrame {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
    pub sha256: [u8; 32],
    pub expected: Option<Vec<u8>>,
    pub bound: usize,
    pub(crate) source_header: Option<[u8; 44]>,
}

struct PendingFrame { width: usize, height: usize, pixels: Vec<u8>, reference: Option<Vec<u8>>, bound: usize }
static PENDING_FRAME: std::sync::Mutex<Option<PendingFrame>> = std::sync::Mutex::new(None);

static JUDGED_ENABLED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static READBACK_ENABLED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static READBACK_ERROR: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

static JUDGED_SEQUENCE: AtomicU64 = AtomicU64::new(0);
static JUDGED_RUNNER: AtomicU64 = AtomicU64::new(0);

fn judged_path() -> String {
    let dir = if cfg!(target_os = "breenix") { "/dev/shm" } else { "/tmp" };
    std::format!("{dir}/.suite-judged-{}-{}", JUDGED_RUNNER.load(Ordering::Relaxed), JUDGED_SEQUENCE.load(Ordering::Relaxed))
}

/// Hand off the exact surface just judged, before it is modified or dropped.
/// Call after the comparison even when it failed. In-memory shared-file transport avoids a full-frame
/// pipe blocking the child while its parent waits for it to exit; no disk I/O is measured. Collection is outside
/// the measured case window; the parent verifies length, canonical form and SHA-256.
pub fn judged(frame: &FrameBuf) -> CaseResult { judged_with_reference(frame,None) }

/// Hand off an independently constructed reference with the exact judged surface.
pub fn judged_with_reference(frame:&FrameBuf,expected:Option<&FrameBuf>)->CaseResult {
    judged_with_bound(frame, expected, 0)
}
/// Snapshot the pixels and the pixel-difference bound actually used by the comparison.
pub fn judged_with_bound(frame:&FrameBuf,expected:Option<&FrameBuf>,bound:usize)->CaseResult {
    check(JUDGED_ENABLED.load(Ordering::Relaxed), "judged transport is not enabled for this suite")?;
    check(running_case().is_some(), "judged() called outside a suite case")?;
    let size = frame.width.checked_mul(frame.height).and_then(|n| n.checked_mul(4))
        .filter(|&n| n <= i32::MAX as usize).ok_or("judged frame dimensions overflow")?;
    check(frame.width > 0 && frame.height > 0 && frame.width <= 16384 && frame.height <= 16384,
        "judged frame dimensions outside surface contract")?;
    let mut pixels = Vec::new();
    pixels.try_reserve_exact(size).map_err(|_| "judged frame allocation failed")?;
    for y in 0..frame.height { for x in 0..frame.width {
        let p = frame.get_pixel(x, y);
        pixels.extend_from_slice(&[p.b, p.g, p.r, 255]);
    } }
    let reference=if let Some(e)=expected {
        check((e.width,e.height)==(frame.width,frame.height),"reference dimensions differ from judged surface")?;
        let mut bytes=Vec::with_capacity(size);
        for y in 0..e.height {for x in 0..e.width {let p=e.get_pixel(x,y);bytes.extend_from_slice(&[p.b,p.g,p.r,255]);}}
        Some(bytes)
    }else{None};
    let mut pending = PENDING_FRAME.lock().unwrap();
    check(pending.is_none(), "a case may hand off only one judged frame")?;
    *pending = Some(PendingFrame { width: frame.width, height: frame.height, pixels, reference, bound });
    Ok(())
}
/// Snapshot tightly packed read-back BGRX rows, without creating a CPU canvas or GUI stage.
/// Repeated GPU comparisons replace the snapshot with the last picture actually judged.
/// Publication and hashing wait until the case timer has stopped, as for `judged`.
/// X is canonicalized to 255; the caller compares the original bytes before this handoff.
pub fn judged_readback(bytes: &[u8], width: u32, height: u32) -> CaseResult {
    judged_readback_owned(bytes.to_vec(), width, height)
}

/// Retain an owned judged readback without copying its pixel allocation.
pub fn judged_readback_owned(bytes: Vec<u8>, width: u32, height: u32) -> CaseResult {
    let result = snapshot_readback(bytes, width, height);
    // Comparators also serve negative checks. Retain transport failures for publication
    // so a caller can preserve its pixel result without silently losing evidence.
    if let Err(CaseError::Fail(message)) = &result {
        *READBACK_ERROR.lock().unwrap() = Some(message.clone());
    }
    result
}

fn snapshot_readback(pixels: Vec<u8>, width: u32, height: u32) -> CaseResult {
    check(JUDGED_ENABLED.load(Ordering::Relaxed) || READBACK_ENABLED.load(Ordering::Relaxed), "judged transport is not enabled for this suite")?;
    check(running_case().is_some(), "judged_readback() called outside a suite case")?;
    check(width > 0 && height > 0 && width <= 16384 && height <= 16384,
        "judged readback dimensions outside surface contract")?;
    let size = (width as usize).checked_mul(height as usize).and_then(|n| n.checked_mul(4))
        .filter(|&n| n <= i32::MAX as usize).ok_or("judged readback dimensions overflow")?;
    check(pixels.len() == size, "judged readback length differs from dimensions")?;
    *PENDING_FRAME.lock().unwrap() = Some(PendingFrame {
        width: width as usize, height: height as usize, pixels, reference: None, bound: 0,
    });
    Ok(())
}

fn judged_transport_enabled(gui: bool, suite: &str) -> bool {
    gui || suite == "gpu"
}

fn publish_judged() -> CaseResult {
    use std::io::Write;
    let pending = PENDING_FRAME.lock().unwrap().take();
    if let Some(error) = READBACK_ERROR.lock().unwrap().take() { return fail(error); }
    let Some(PendingFrame { width, height, mut pixels, reference, bound }) = pending else { return Ok(()); };
    for pixel in pixels.chunks_exact_mut(4) { pixel[3] = 255; }
    let digest = libpixcheck::sha256(&pixels);
    let path = judged_path();
    let write = || -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path)?;
        file.write_all(b"JDG3")?;
        file.write_all(&(width as u32).to_le_bytes())?;
        file.write_all(&(height as u32).to_le_bytes())?;
        file.write_all(&digest)?;
        file.write_all(&(bound as u64).to_le_bytes())?;
        file.write_all(&u32::from(reference.is_some()).to_le_bytes())?;
        file.write_all(&pixels)?;
        if let Some(bytes)=&reference {file.write_all(&libpixcheck::sha256(bytes))?;file.write_all(bytes)?;}
        drop(file);
        Ok(())
    };
    write().map_err(|error| CaseError::Fail(std::format!("judged frame handoff: {error}")))
}

fn collect_judged() -> Result<Option<JudgedFrame>, String> {
    use std::io::Read;
    if !JUDGED_ENABLED.load(Ordering::Relaxed) && !READBACK_ENABLED.load(Ordering::Relaxed) { return Ok(None); }
    let path = judged_path();
    let result = (|| {
        let mut file = match std::fs::File::open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(std::format!("judged frame open: {e}")),
        };
        let mut header = [0u8; 44];
        file.read_exact(&mut header).map_err(|_| "judged frame header truncated")?;
        if &header[..4] != b"JDG1" && &header[..4] != b"JDG2" && &header[..4] != b"JDG3" { return Err(String::from("judged frame header invalid")); }
        let width = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
        let height = u32::from_le_bytes(header[8..12].try_into().unwrap()) as usize;
        if width == 0 || height == 0 || width > 16384 || height > 16384 {
            return Err(String::from("judged frame dimensions invalid"));
        }
        let size = width.checked_mul(height).and_then(|n| n.checked_mul(4)).ok_or("judged frame size overflow")?;
        let (bound, has_reference, extra) = if &header[..4] == b"JDG3" {
            let mut more = [0u8; 12]; file.read_exact(&mut more).map_err(|_| "judged metadata truncated")?;
            let bound = u64::from_le_bytes(more[..8].try_into().unwrap());
            let flag = u32::from_le_bytes(more[8..].try_into().unwrap());
            if flag > 1 || bound > width as u64 * height as u64 { return Err("judged bound or reference flag invalid".into()); }
            (bound as usize, flag == 1, 12)
        } else { (0, &header[..4] == b"JDG2", 0) };
        let total=44+extra+size+if has_reference{32+size}else{0};
        if file.metadata().map_err(|_| "judged frame metadata unavailable")?.len() != total as u64 {
            return Err(String::from("judged frame length differs from header"));
        }
        let mut pixels = Vec::new();
        pixels.try_reserve_exact(size).map_err(|_| "judged frame allocation failed")?;
        pixels.resize(size, 0);
        file.read_exact(&mut pixels).map_err(|_| "judged frame pixels truncated")?;
        if pixels.chunks_exact(4).any(|p| p[3] != 255) { return Err(String::from("judged frame is not canonical")); }
        let sha256 = libpixcheck::sha256(&pixels);
        if header[12..44] != sha256 { return Err(String::from("judged frame SHA-256 differs from handoff")); }
        let expected=if has_reference {
            let mut hash=[0u8;32];file.read_exact(&mut hash).map_err(|_|"reference hash truncated")?;
            let mut bytes=std::vec![0;size];file.read_exact(&mut bytes).map_err(|_|"reference pixels truncated")?;
            if bytes.chunks_exact(4).any(|p|p[3]!=255) || libpixcheck::sha256(&bytes)!=hash {return Err(String::from("reference snapshot invalid"));}
            Some(bytes)
        }else{None};
        Ok(Some(JudgedFrame { width, height, pixels, sha256, expected, bound, source_header: Some(header) }))
    })();
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_file(std::format!("{}.new", judged_path()));
    result
}

/// Measured frame times for the timing spotlight (microseconds), never UI animation time.
#[derive(Clone)]
pub struct FrameTiming {pub frame_us:Vec<u32>,pub budget_us:u32}
pub fn timing(frame_us:&[u32],budget_us:u32)->CaseResult {
    check(JUDGED_ENABLED.load(Ordering::Relaxed) && running_case().is_some(),"timing outside BreenGL case")?;
    check(!frame_us.is_empty() && frame_us.len()<=64 && budget_us>0,"invalid frame timing samples")?;
    let mut text=std::format!("{budget_us}");for t in frame_us {let _=write!(text," {t}");}
    std::fs::write(std::format!("{}.time",judged_path()),text).map_err(|e|CaseError::Fail(e.to_string()))
}
fn collect_timing()->Result<Option<FrameTiming>,String> {
    if !JUDGED_ENABLED.load(Ordering::Relaxed){return Ok(None);}
    let path=std::format!("{}.time",judged_path());
    let bytes=match std::fs::read_to_string(&path){Ok(b)=>b,Err(e) if e.kind()==std::io::ErrorKind::NotFound=>return Ok(None),Err(e)=>return Err(e.to_string())};
    let _=std::fs::remove_file(path);
    let mut words=bytes.split_whitespace();let budget_us=words.next().and_then(|v|v.parse().ok()).ok_or("invalid timing budget")?;
    let frame_us=words.map(str::parse).collect::<Result<Vec<u32>,_>>().map_err(|_|"invalid timing sample")?;
    if budget_us==0 || frame_us.is_empty() || frame_us.len()>64{return Err("invalid timing snapshot".into());}
    Ok(Some(FrameTiming{frame_us,budget_us}))
}

/// Input evidence captured at the handler that the case actually exercises.
#[derive(Clone, Default)]
pub struct InputTrace { pub points: Vec<libgfx_ref::stage::InputPoint>, pub hit: String }
static INPUT_TRACE: std::sync::Mutex<Option<InputTrace>> = std::sync::Mutex::new(None);
fn input_label(hit:&str)->String {
    let mut label=hit.split_whitespace().collect::<Vec<_>>().join(" ");
    if label.len()>192 {let mut end=189;while !label.is_char_boundary(end){end-=1;}label.truncate(end);label.push_str("...");}
    label
}
pub fn input_step(x:i32,y:i32,pressed:bool,hit:&str) {
    if !JUDGED_ENABLED.load(Ordering::Relaxed) {return;}
    let mut trace=INPUT_TRACE.lock().unwrap();
    let t=trace.get_or_insert_with(InputTrace::default);
    if t.points.len()<256 {t.points.push(libgfx_ref::stage::InputPoint{x,y,pressed});}
    if !hit.is_empty() {t.hit=input_label(hit);}
}
pub fn input_key(hit:&str) {
    if !JUDGED_ENABLED.load(Ordering::Relaxed) {return;}
    INPUT_TRACE.lock().unwrap().get_or_insert_with(InputTrace::default).hit=input_label(hit);
}
fn publish_input()->CaseResult {
    let Some(t)=INPUT_TRACE.lock().unwrap().take() else{return Ok(());};
    let hit=if t.hit.is_empty(){std::format!("{}: no widget response",running_case().unwrap_or("input"))}else{t.hit};
    let mut body=std::format!("{hit}\n");
    for p in t.points {let _=writeln!(body,"{} {} {}",p.x,p.y,u8::from(p.pressed));}
    let digest=libpixcheck::sha256(body.as_bytes());
    let mut bytes=digest.to_vec();bytes.extend_from_slice(body.as_bytes());
    std::fs::write(std::format!("{}.input",judged_path()),bytes).map_err(|e|CaseError::Fail(e.to_string()))
}
pub(super) fn collect_input()->Result<Option<InputTrace>,String> {
    let path=std::format!("{}.input",judged_path());
    let bytes=match std::fs::read(&path){Ok(v)=>v,Err(e) if e.kind()==std::io::ErrorKind::NotFound=>return Ok(None),Err(e)=>return Err(e.to_string())};
    let _=std::fs::remove_file(path);
    if bytes.len()<32 || libpixcheck::sha256(&bytes[32..])!=bytes[..32] {return Err("input snapshot hash differs".into());}
    let text=core::str::from_utf8(&bytes[32..]).map_err(|_|"input snapshot not text")?;
    let mut lines=text.lines();let hit=String::from(lines.next().ok_or("input target missing")?);
    let mut points=Vec::new();
    for line in lines {
        let words=line.split_whitespace().map(str::parse).collect::<Result<Vec<i32>,_>>().map_err(|_|"invalid input point")?;
        if words.len()!=3 || !(0..=1).contains(&words[2]) || words[..2].iter().any(|v|v.abs_diff(0)>1_000_000) || points.len()==256 {return Err("invalid input point".into());}
        points.push(libgfx_ref::stage::InputPoint{x:words[0],y:words[1],pressed:words[2]==1});
    }
    Ok(Some(InputTrace{points,hit}))
}

fn publish_values() -> CaseResult {
    if !JUDGED_ENABLED.load(Ordering::Relaxed) { return Ok(()); }
    let lines = VALUE_LINES.lock().unwrap();
    let mut bytes = libpixcheck::sha256(lines.as_bytes()).to_vec();
    bytes.extend_from_slice(lines.as_bytes());
    std::fs::write(std::format!("{}.values", judged_path()), bytes).map_err(|e| CaseError::Fail(e.to_string()))
}
fn collect_values(suite: &str, case: &str) -> Result<Vec<Value>, String> {
    let path = std::format!("{}.values", judged_path());
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.to_string()),
    };
    let _ = std::fs::remove_file(path);
    if bytes.len() < 32 || libpixcheck::sha256(&bytes[32..]) != bytes[..32] { return Err("VALUE snapshot hash differs".into()); }
    let lines = core::str::from_utf8(&bytes[32..]).map_err(|_| "VALUE snapshot is not text")?;
    let mut values = Vec::new();
    for line in lines.lines() {
        let words: Vec<_> = line.split_whitespace().collect();
        let ["SUITE", id, "VALUE", name, quantity, rest @ ..] = words.as_slice() else { return Err("invalid VALUE record".into()); };
        if *id != suite || *name != case || values.len() >= RECORDS_PER_CASE as usize { return Err("VALUE record belongs to another case or exceeds the serial cap".into()); }
        let (name, quantity) = quantity.split_once('=').ok_or("invalid VALUE quantity")?;
        let (number, unit) = number_unit(quantity).ok_or("invalid VALUE number")?;
        let expect = match rest {
            [] => None,
            [range] => {
                let (lo, hi) = range.strip_prefix("expect=").and_then(|v|v.split_once("..")).ok_or("invalid VALUE bound")?;
                let lo = lo.parse().map_err(|_| "invalid VALUE lower bound")?;
                let (hi, bound_unit) = number_unit(hi).ok_or("invalid VALUE upper bound")?;
                if bound_unit != unit { return Err("VALUE bound unit differs".into()); }
                Some((lo, hi))
            }
            _ => return Err("invalid VALUE suffix".into()),
        };
        values.push(Value { name: name.into(), number, unit: unit.into(), expect });
    }
    Ok(values)
}

fn frame_hash(frame: Option<&JudgedFrame>) -> String {
    let mut text = String::new();
    if let Some(frame) = frame {
        text.push_str(" sha256=");
        for b in frame.sha256 { let _ = write!(text, "{b:02x}"); }
    }
    text
}

/// One case: its id (lowercase words joined by '-'), the title the manifest gives it,
/// and the function that runs it.
pub struct Case {
    pub supervisor: Option<fn(Fd, Fd) -> i32>,
    pub id: &'static str,
    pub title: &'static str,
    pub run: fn() -> CaseResult,
    /// FRAME checks that must each report one match before the case can pass.
    pub checks: &'static [&'static str],
    /// Whether the case requests local collection (section 8.3).
    pub collects: bool,
}

pub const fn case(id: &'static str, title: &'static str, run: fn() -> CaseResult) -> Case {
    Case { id, title, run, checks: &[], collects: false, supervisor: None }
}

impl Case {
    pub const fn session(self, serve: fn(Fd, Fd) -> i32) -> Self { Self { supervisor: Some(serve), ..self } }
    pub const fn checks(self, checks: &'static [&'static str]) -> Self { Self { checks, ..self } }
    pub const fn collects(self) -> Self { Self { collects: true, ..self } }
}

/// A category of cases, shown as one group with its own progress bar.
pub struct Category {
    pub id: &'static str,
    pub title: &'static str,
    pub cases: &'static [Case],
    /// Milliseconds the full-suite run sits idle before the category's first case,
    /// between `SUITE_IDLE <suite> <category> begin ms=N` and `... end` lines, so a host
    /// can measure the guest at rest just before the category (0: no idle window). The
    /// runner settles for `IDLE_SETTLE_MS` on each side of the window, so neither the
    /// idle notice's own display work nor the category's first case lands inside it
    /// while the host reads the serial lines late.
    pub idle_before_ms: u64,
}

/// The quiet time on each side of an idle window: longer than a host's serial-read and
/// GPU-time sampling intervals, and than the display's redraw interval.
const IDLE_SETTLE_MS: u64 = 1000;

pub const fn category(id: &'static str, title: &'static str, cases: &'static [Case]) -> Category {
    Category { id, title, cases, idle_before_ms: 0 }
}

impl Category {
    /// The same category with an idle window of `ms` before its first case.
    pub const fn idle_before(self, ms: u64) -> Category {
        Category { idle_before_ms: ms, ..self }
    }
}

/// How long a case may run before it is killed and fails, unless the suite sets its own.
/// A named allowance overrides both this default and the suite's own limit.
pub const DEFAULT_CASE_LIMIT_MS: u64 = 10_000;

// ARM64 QEMU 20261124T035533Z-qemu-55077: twice the case time, rounded up
// to 10 seconds and capped at 60. New groups use averages from the measured groups.
#[cfg(target_arch = "aarch64")]
pub const ARM_BUSYBOX_CASE_ALLOWANCES: &[(&str, &str, u64)] = &[
    ("toolchain", "busybox/unpack", 10_000),
    ("toolchain", "busybox/patch", 10_000),
    ("toolchain", "busybox/generators", 40_000),
    ("toolchain", "busybox/configure", 40_000),
    ("toolchain", "busybox/inventory", 20_000),
    ("toolchain", "busybox/build-libbb-1", 60_000),
    ("toolchain", "busybox/build-libbb-2", 60_000),
    ("toolchain", "busybox/build-libbb-3", 60_000),
    ("toolchain", "busybox/build-libbb-4", 60_000),
    ("toolchain", "busybox/build-applets-1", 60_000),
    ("toolchain", "busybox/build-applets-2", 60_000),
    ("toolchain", "busybox/build-applets-3", 50_000),
    ("toolchain", "busybox/build-applets-4", 50_000),
    ("toolchain", "busybox/link-and-list", 20_000),
    ("toolchain", "busybox/required-usage", 10_000),
];

/// Named exceptions to case limits, checked by host tests against the stall deadline.
/// RTC edge selection can span sixteen seconds plus three starting edges;
/// allow reporter headroom without extending any other time-suite case.
/// The breengel workloads plan section 19 names (the 64-file font corpus, inflate fed at
/// every byte split, the PngSuite fixtures, 100 window churns and 300 timed commits) get
/// the workload plus the 1.5 s collection reserve, rounded up.
pub const NAMED_CASE_ALLOWANCES: &[(&str, &str, u64)] = &[
    // K4: twice the 8.2-8.7 s in R240 boot 20261125T061143Z-metal, rounded up to 10 s (E25 ruling 81).
    ("llvm", "llvm/llc-arithmetic-equals-mac", 20_000),
    ("llvm", "llvm/llc-hello-equals-mac", 20_000),
    ("llvm", "llvm/llc-libc-call-equals-mac", 20_000),
    ("llvm", "llvm/llc-loop-equals-mac", 20_000),
    ("llvm", "llvm/llc-struct-equals-mac", 20_000),
    ("llvm", "llvm/llc-object-runs", 20_000),
    // The catalog took 2.2 s on R240. A 60 s network probe bound fits the 120 s stall watchdog.
    ("gui-apps", "bcheck/production-catalog", 60_000),
    // Eighteen sequential launches share a case deadline below the suite stall watchdog.
    ("gui-apps", "desktop/launch-each", 80_000),
    ("time", "clocks/rate-counter", 25_000),
    ("toolchain", "linker/links-reference-objects", 30_000),
    ("toolchain", "c-core/corpus-three-producers", 45_000),
    ("toolchain", "c-core/hello-over-ssh", 60_000),
    // E25 ruling 55: shared object builds, the category build and both execution sets.
    ("toolchain", "libc-suite/dirent-glob", 30_000),
    // E25 ruling 56: projected native build and execution times exceed five seconds.
    ("toolchain", "libc-suite/getopt-env", 30_000),
    ("toolchain", "libc-suite/locale-wchar", 30_000),
    ("toolchain", "libc-suite/math", 30_000),
    ("toolchain", "libc-suite/pthread", 30_000),
    ("toolchain", "libc-suite/stdio", 30_000),
    ("toolchain", "libc-suite/string-stdlib", 30_000),
    // E25 ruling 68: twice the accepted R240 time, rounded up to 10 s, at most 60 s.
    ("toolchain", "busybox/unpack", 20_000),
    ("toolchain", "busybox/patch", 10_000),
    ("toolchain", "busybox/generators", 50_000),
    // Serial timestamp bounds for the two steps of the measured configure case.
    ("toolchain", "busybox/configure", 40_000),
    ("toolchain", "busybox/inventory", 30_000),
    ("toolchain", "busybox/build-libbb-1", 50_000),
    ("toolchain", "busybox/build-libbb-2", 50_000),
    ("toolchain", "busybox/build-libbb-3", 50_000),
    ("toolchain", "busybox/build-libbb-4", 60_000),
    ("toolchain", "busybox/build-applets-1", 50_000),
    ("toolchain", "busybox/build-applets-2", 50_000),
    // Budget each half using two thirds of the measured 34.280 s group.
    ("toolchain", "busybox/build-applets-3", 50_000),
    ("toolchain", "busybox/build-applets-4", 50_000),
    ("toolchain", "busybox/link-and-list", 20_000),
    ("toolchain", "busybox/required-usage", 10_000),
    // E25 ruling 81: measure the staged fixture comparison on the R240.
    ("rust-host", "libc-surface/file-mmap", 60_000),
    // E25 gives the restricted SSH listener 45 s plus setup and cleanup time.
    ("transfer-fixture", "fixture/listener-lease", 60_000),
    ("breengel", "font-parser/corpus", 20_000),
    ("breengel", "inflate/byte-split", 20_000),
    ("breengel", "png-decode/independent-fixtures", 20_000),
    ("breengel", "windows/churn", 20_000),
    ("breengel", "composition/present-rate", 20_000),
    // GUI plan section 19: the fixed real-time workloads and stepped stress windows.
    ("window-manager", "performance/typing-latency", 20_000),
    ("window-manager", "performance/pointer-latency", 20_000),
    ("window-manager", "performance/latency-under-animation", 20_000),
    ("window-manager", "performance/present-latency", 20_000),
    ("window-manager", "performance/frame-floor", 20_000),
    ("window-manager", "performance/idle-cpu", 20_000),
    ("window-manager", "performance/clipboard-latency", 20_000),
    ("window-manager", "liveness/stress-animation", 30_000),
    ("window-manager", "liveness/memory-bounded", 40_000),
    // GUI plan section 19: scenario and repeated session cleanup allowances. The 17 other
    // proof/ cases left the manifest in 829d39d8 (docs/gui/plan.md section 17 catalog).
    ("ui-testing", "proof/fault-wrong-color", 20_000),
    ("ui-testing", "proof/fault-stale-pixels", 20_000),
    ("ui-testing", "proof/fault-drop-key", 20_000),
    ("ui-testing", "proof/fault-hang", 20_000),
    ("ui-testing", "proof/form-scenario", 20_000),
    ("ui-testing", "proof/menu-scenario", 20_000),
    ("ui-testing", "proof/list-scenario", 20_000),
    ("ui-testing", "proof/wm-focus-scenario", 20_000),
    ("ui-testing", "proof/wm-stack-scenario", 20_000),
    ("ui-testing", "sessions/twenty-sessions", 60_000),
    // Three 4 MiB atomic saves, one per writable SMB share: 8.3-8.7 s on the R240
    // (20261113T133935Z-metal, 20261115T040604Z-metal) and 9.8-10.2 s on ARM64 QEMU
    // (20261113T092835Z-qemu, 20261113T092052Z-qemu). Twice the R240 time, rounded up.
    ("network-shares", "smb/atomic-save", 20_000),
    // Two authenticated logins, host-injected keys and init's respawn delay.
    ("console", "getty/logout-reacquires", 30_000),
    ("console", "getty/independent-sessions", 30_000),
    // Boot-host OpenSSH over the serial console: a key scan and two logins with full key exchanges.
    ("users", "ssh/openssh-operator", 30_000),
    ("users", "ssh/openssh-root-refused", 30_000),
    #[cfg(feature = "dynamic")] ("dynamic", "dynamic/interp-runs-program", 60_000),
    #[cfg(feature = "dynamic")] ("dynamic", "dynamic/missing-interp-fails", 60_000),
    #[cfg(feature = "dynamic")] ("dynamic", "dynamic/dso-relocs-and-tls", 60_000),
];

/// In a case's process, when its limit passes, in monotonic nanoseconds; 0 elsewhere.
static CASE_DEADLINE_NS: AtomicU64 = AtomicU64::new(0);
// Ruling 52 (gpu.md): gpu/textures/upload-visibility excludes catalogue warm-up, and ruling
// B38 has breengel's composition/irq-bound wait for its contexts' warm-up before it measures.
// A private pipe starts each one's timed window once.
static CASE_WINDOW_FD: AtomicI32 = AtomicI32::new(-1);
/// The cases whose timed window starts when they say, after their contexts have warmed.
const WARMED_WINDOWS: [(&str, &str); 2] = [("gpu", "textures/upload-visibility"), ("breengel", "composition/irq-bound")];

/// What the case's process published with its judged frame for the stage's pictures
/// (ruling B36): a window holding a GPU copy of the frame, `(id, width, height)`, or the
/// stage's own frame, as the scanout shows it.
#[derive(Clone, Copy)]
enum Published { Window(u64, u32, u32), Stage }
static PUBLISHED: std::sync::Mutex<Option<Published>> = std::sync::Mutex::new(None);
/// In a case's process: the pipe it tells the runner on, and the one the runner answers on
/// once it has sampled the frame.
static PUBLISHED_FD: AtomicI32 = AtomicI32::new(-1);
static SAMPLED_FD: AtomicI32 = AtomicI32::new(-1);
/// In a GUI suite's case process: the pipe it asks the runner to draw the stage on, and the
/// one the runner answers on (`suite_stage::remote`).
static STAGE_REQUEST_FD: AtomicI32 = AtomicI32::new(-1);
static STAGE_ANSWER_FD: AtomicI32 = AtomicI32::new(-1);

fn write_all(fd: Fd, mut bytes: &[u8]) -> bool {
    while !bytes.is_empty() {
        match io::write(fd, bytes) {
            Ok(n) if n > 0 => bytes = &bytes[n..],
            _ => return false,
        }
    }
    true
}

/// Fill `buf` from `fd`, sleeping in poll until each part is readable.
fn read_exact(fd: Fd, buf: &mut [u8]) -> bool {
    let mut at = 0;
    while at < buf.len() {
        let mut fds = [PollFd::new(fd, poll_events::POLLIN)];
        if io::poll(&mut fds, -1).is_err() {
            return false;
        }
        match io::read(fd, &mut buf[at..]) {
            Ok(n) if n > 0 => at += n,
            _ => return false,
        }
    }
    true
}

/// A length-prefixed message on `fd`.
fn read_message(fd: Fd) -> Option<Vec<u8>> {
    let mut len = [0u8; 4];
    if !read_exact(fd, &mut len) {
        return None;
    }
    let mut message = std::vec![0u8; u32::from_le_bytes(len) as usize];
    read_exact(fd, &mut message).then_some(message)
}

/// A length-prefixed message on `fd`, in one write, so its reader wakes once for the whole message.
fn write_message(fd: Fd, message: &[u8]) -> bool {
    let mut framed = Vec::with_capacity(4 + message.len());
    framed.extend_from_slice(&(message.len() as u32).to_le_bytes());
    framed.extend_from_slice(message);
    write_all(fd, &framed)
}

/// In a GUI suite's case process: send `request` to the runner's stage and return its answer.
pub(crate) fn stage_call(request: &[u8]) -> Result<Vec<u8>, String> {
    let (tell, answer) = (STAGE_REQUEST_FD.load(Ordering::Relaxed), STAGE_ANSWER_FD.load(Ordering::Relaxed));
    if tell < 0 || answer < 0 {
        return Err(String::from("this process has no runner to draw the stage"));
    }
    if !write_message(Fd::from_raw(tell as u64), request) {
        return Err(String::from("the stage request could not be sent to the runner"));
    }
    read_message(Fd::from_raw(answer as u64)).ok_or_else(|| String::from("the runner did not answer the stage request"))
}

/// The window `id`, `width` x `height`, holds a GPU copy of the judged frame this case hands
/// over; the stage samples it once the case's measured window has ended, before this
/// process exits.
pub fn judged_picture_window(id: u64, width: u32, height: u32) {
    *PUBLISHED.lock().unwrap() = Some(Published::Window(id, width, height));
}

/// The judged frame this case hands over is the stage's own frame, as the scanout shows it.
pub fn judged_picture_stage() {
    *PUBLISHED.lock().unwrap() = Some(Published::Stage);
}

/// In the case's process, after its report: give the display back, tell the runner what was
/// published, and wait, at most 5 s, for it to sample the frame.
fn hand_over_picture() {
    let Some(published) = PUBLISHED.lock().unwrap().take() else { return };
    let (tell, answer) = (PUBLISHED_FD.load(Ordering::Relaxed), SAMPLED_FD.load(Ordering::Relaxed));
    if tell < 0 || answer < 0 {
        return;
    }
    let _ = graphics::give_back_display();
    let mut message = [0u8; 24];
    let (kind, id, width, height) = match published {
        Published::Window(id, w, h) => (1u32, id, w, h),
        Published::Stage => (2, 0, 0, 0),
    };
    message[..4].copy_from_slice(&kind.to_le_bytes());
    message[4..8].copy_from_slice(&width.to_le_bytes());
    message[8..12].copy_from_slice(&height.to_le_bytes());
    message[16..].copy_from_slice(&id.to_le_bytes());
    if io::write(Fd::from_raw(tell as u64), &message).ok() != Some(24) {
        return;
    }
    let mut fds = [PollFd::new(Fd::from_raw(answer as u64), poll_events::POLLIN)];
    if io::poll(&mut fds, 5_000).is_ok_and(|n| n > 0) {
        let mut byte = [0u8; 1];
        let _ = io::read(Fd::from_raw(answer as u64), &mut byte);
    }
}

/// The runner's side: what a case's 24-byte message says it published.
fn published(message: &[u8; 24]) -> Option<crate::suite_stage::Published> {
    let word = |at: usize| u32::from_le_bytes(message[at..at + 4].try_into().unwrap());
    let id = u64::from_le_bytes(message[16..].try_into().unwrap());
    match word(0) {
        1 => Some(crate::suite_stage::Published::Window { id, width: word(4) as usize, height: word(8) as usize }),
        2 => Some(crate::suite_stage::Published::Stage),
        _ => None,
    }
}

/// Start the case's ten-second window after its contexts have warmed.
/// This one-shot signal is available only in the `WARMED_WINDOWS` cases; setup is still
/// bounded by the runner and host progress supervision.
pub fn start_case_window() -> CaseResult {
    let fd = CASE_WINDOW_FD.swap(-1, Ordering::Relaxed);
    if fd < 0 { return fail("this case has no pending timed window"); }
    let now = monotonic_ns().ok_or_else(|| CaseError::Fail(String::from("no monotonic clock")))? as u64;
    screen::start_window(now);
    CASE_DEADLINE_NS.store(now + DEFAULT_CASE_LIMIT_MS * 1_000_000, Ordering::Relaxed);
    let sent = io::write(Fd::from_raw(fd as u64), &now.to_le_bytes());
    let _ = io::close(Fd::from_raw(fd as u64));
    match sent {
        Ok(8) => Ok(()),
        _ => fail("could not start the case's timed window"),
    }
}

/// The milliseconds left before the running case is killed, or `u64::MAX` when called
/// outside a case.
pub fn case_ms_left() -> u64 {
    let deadline = CASE_DEADLINE_NS.load(Ordering::Relaxed);
    if deadline == 0 {
        return u64::MAX;
    }
    match monotonic_ns() {
        Some(now) => {
            let excluded = (now as u64).saturating_sub(screen::elapsed_ns(0, now as u64));
            deadline.saturating_add(excluded).saturating_sub(now as u64) / 1_000_000
        },
        None => 0,
    }
}

/// In a case's process, the case's `<category>/<case>`.
static CASE_NAME: OnceLock<String> = OnceLock::new();

/// In a case's process, the running case's `<category>/<case>`; `None` outside a case.
/// Lets one function serve many cases that differ only by name, such as a case that
/// runs the program of the same name.
pub fn running_case() -> Option<&'static str> {
    CASE_NAME.get().map(String::as_str)
}

/// In a case's process, a close-on-exec copy of the suite's stdout for its VALUE and
/// WAIT records; -1 elsewhere.
static RECORD_FD: AtomicI32 = AtomicI32::new(-1);
/// In a case's process, the write end of the runner's pipe for the live panel's copy
/// of its records (close-on-exec, non-blocking); -1 elsewhere or with the strip off.
static LIVE_FD: AtomicI32 = AtomicI32::new(-1);
/// The mandatory GUI result writer: blocking and close-on-exec, held only by the case.
static RESULT_FD: AtomicI32 = AtomicI32::new(-1);
/// Runner transcript; GUI subreapers may supply an inherited destination.
static TRANSCRIPT_FD: AtomicI32 = AtomicI32::new(1);

/// Write one complete GUI result line (without its newline) in one blocking write.
/// The runner validates and binds the record, including records used by its negative fixtures.
pub fn result_record(line: &str) -> CaseResult {
    let fd = RESULT_FD.load(Ordering::Relaxed);
    if fd < 0 { return fail("GUI result transport is not active"); }
    let bytes = if line.len() + 1 > result::MAX_RECORD_BYTES || line.contains(['\n', '\r']) {
        // Refuse on both sides even if the caller ignores the returned error.
        b"invalid oversized or multiline result\n".to_vec()
    } else { std::format!("{line}\n").into_bytes() };
    loop {
        match io::write(Fd::from_raw(fd as u64), &bytes) {
            Err(Error::Os(crate::errno::Errno::EINTR)) => continue,
            Ok(n) if n == bytes.len() => break,
            Ok(_) => return fail("short GUI result write"),
            Err(error) => return Err(error.into()),
        }
    }
    if bytes.starts_with(b"invalid ") { fail("GUI result exceeds 4096 bytes or contains a newline") } else { Ok(()) }
}

/// A helper must not retain or explicitly keep the case's result authority.
pub(crate) fn close_result_output() {
    session_runner::clear_session_control();
    let fd = RESULT_FD.swap(-1, Ordering::Relaxed);
    if fd >= 0 { let _ = io::close(Fd::from_raw(fd as u64)); }
}
/// In a case's process, `SUITE <id> ` and the case's `<category>/<case>`.
static RECORD_NAMES: OnceLock<(String, String)> = OnceLock::new();
/// Records this process has printed.
static RECORDS: AtomicU32 = AtomicU32::new(0);
// Exact VALUE lines sent to serial, transported after the case timer stops.
static VALUE_LINES: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

/// Write a short diagnostic line on the running case's serial descriptor.
pub fn case_diagnostic(line: &str) {
    let fd = RECORD_FD.load(Ordering::Relaxed);
    if fd >= 0 && line.len() <= 1024 && !line.contains(['\n', '\r'])
        && RECORDS.fetch_add(1, Ordering::Relaxed) < RECORDS_PER_CASE
    {
        emit_to(Fd::from_raw(fd as u64), line);
    }
}

/// The most VALUE and WAIT records one case process prints.
pub const RECORDS_PER_CASE: u32 = 12;

/// Print one record for the running case; nothing outside a case or past the cap.
fn record(kind: &str, rest: &str) {
    let _ = record_with(kind, rest, || Ok(()));
}

/// Prepare any accompanying evidence after reserving a record slot.
fn record_with(kind: &str, rest: &str, prepare: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    let fd = RECORD_FD.load(Ordering::Relaxed);
    let Some((prefix, name)) = RECORD_NAMES.get() else { return Ok(()) };
    if fd < 0 || RECORDS.fetch_add(1, Ordering::Relaxed) >= RECORDS_PER_CASE {
        return Ok(());
    }
    let prepared = prepare();
    let line = std::format!("{prefix}{kind} {name} {rest}");
    emit_to(Fd::from_raw(fd as u64), &line);
    if kind == "VALUE" && JUDGED_ENABLED.load(Ordering::Relaxed) {
        let mut lines = VALUE_LINES.lock().unwrap();
        lines.push_str(&line);
        lines.push('\n');
    }
    let live = LIVE_FD.load(Ordering::Relaxed);
    if live >= 0 {
        // One write of a short line: whole or not at all, and never blocking the case.
        let _ = io::write(Fd::from_raw(live as u64), std::format!("{line}\n").as_bytes());
    }
    prepared
}

/// Report bounded UI retention metadata through the case's serial descriptor.
pub fn evidence_bundle(label: &str, bytes: usize, hash: &str, result: &str, path: &str) -> Result<(), String> {
    for (word, cap) in [(label, 23), (hash, 64), (result, 64), (path, 256)] {
        if word.is_empty() || word.len() > cap || word.bytes().any(|b| b.is_ascii_whitespace() || !b.is_ascii_graphic()) {
            return Err("invalid evidence record field".into());
        }
    }
    let fields = std::format!("label={label} bytes={bytes} sha256={hash} result={result} path={path}");
    record_with("EVIDENCE bundle", &fields, || {
        if bytes != 0 && result.starts_with("disk-only:") {
            // The artifact writer synced the bundle before retain() read its bytes.
            // Publish the record even if marking fails so the scorer checks the disk.
            let marker = std::path::Path::new(path).join(sequence::DISK_ONLY_MARKER);
            std::fs::write(marker, []).map_err(|error| std::format!("mark disk-only evidence: {error}"))?;
        }
        Ok(())
    })
}

static HOSTKEY_METHOD: OnceLock<String> = OnceLock::new();
static HOSTKEY_SEQ: AtomicU64 = AtomicU64::new(0);

/// The launcher's declared method and missing keys, if any.
pub fn hostkey_method() -> Option<&'static str> {
    HOSTKEY_METHOD.get().map(String::as_str)
}

/// Ask the launcher to press ordered chords through the case's serial record path.
/// The case must check the resulting guest state before it reports success.
pub fn hostkeys(chords: &str) -> Result<u64, String> {
    hostkeys_request(chords, None)
}

fn hostkeys_request(chords: &str, ticket: Option<u64>) -> Result<u64, String> {
    let method = hostkey_method().filter(|value| !value.is_empty())
        .ok_or_else(|| String::from("no host key path"))?;
    let (path, missing) = method.split_once(";missing=").unwrap_or((method, ""));
    for chord in chords.split(',') {
        if chord.is_empty() || !chord.split('-').all(is_word) {
            return Err(std::format!("invalid host key chord {chord}"));
        }
        if chord.split('-').any(|key| missing.split(',').any(|m| key == m)) {
            return Err(std::format!("no host key path for {chord} on {path}"));
        }
    }
    if RECORD_FD.load(Ordering::Relaxed) < 0 || RECORDS.load(Ordering::Relaxed) >= RECORDS_PER_CASE {
        return Err(String::from("host key record unavailable"));
    }
    usb_input_attached()?;
    let seq = HOSTKEY_SEQ.fetch_add(1, Ordering::Relaxed);
    let tag = ticket.map_or_else(String::new, |n| std::format!(" ticket={n}"));
    record("HOSTKEY", &std::format!("seq={seq} keys={chords}{tag}"));
    Ok(seq)
}

/// Ask the boot host to move its real virtual tablet and set its buttons (HID order).
/// Success means only that a request was emitted; the case must observe client delivery.
pub fn hostpointer(x: u32, y: u32, width: u32, height: u32, buttons: u32, wheel: i32) -> Result<u64, String> {
    hostpointer_request(x, y, width, height, buttons, wheel, None)
}

fn hostpointer_request(x: u32, y: u32, width: u32, height: u32, buttons: u32, wheel: i32, ticket: Option<u64>) -> Result<u64, String> {
    hostkey_method().filter(|v| !v.is_empty()).ok_or("no host pointer path")?;
    if width < 2 || height < 2 || x >= width || y >= height || buttons > 7 || !(-1..=1).contains(&wheel) {
        return Err(String::from("invalid host pointer coordinates, buttons or wheel"));
    }
    if RECORD_FD.load(Ordering::Relaxed) < 0 || RECORDS.load(Ordering::Relaxed) >= RECORDS_PER_CASE {
        return Err(String::from("host pointer record unavailable"));
    }
    usb_input_attached()?;
    let seq = HOSTKEY_SEQ.fetch_add(1, Ordering::Relaxed);
    let tag = ticket.map_or_else(String::new, |n| std::format!(" ticket={n}"));
    record("HOSTPOINTER", &std::format!("seq={seq} x={x} y={y} width={width} height={height} buttons={buttons} wheel={wheel}{tag}"));
    Ok(seq)
}

// A case runs in its own process. Include its pid so a retained ACK from an
// earlier case cannot satisfy a new request after the per-process seq resets.
fn host_ack_ticket() -> Result<u64, String> {
    let pid = process::getpid().map_err(|e| e.to_string())?.raw();
    let seq = HOSTKEY_SEQ.load(Ordering::Relaxed).checked_add(1)
        .filter(|n| *n <= u32::MAX as u64).ok_or("host ACK ticket exhausted")?;
    Ok((pid << 32) | seq)
}

/// W14: return the guest delivery timestamp. The serial path uses its final
/// ticketed BXKEY_ACK; native devices are observed through the input stream.
pub fn hostkeys_acked(chords: &str) -> Result<u64, String> {
    if hostkey_method().is_some_and(|v| v.split(';').next() != Some("host-channel")) {
        return host_input::keys(chords, || hostkeys_request(chords, None));
    }
    let ticket = host_ack_ticket()?;
    hostkeys_request(chords, Some(ticket))?;
    wait_host_ack(ticket, "BXKEY_ACK")
}

/// W14: wait for the parking request's serial ACK or native motion batch.
pub fn hostpointer_acked(x: u32, y: u32, width: u32, height: u32, buttons: u32, wheel: i32) -> Result<u64, String> {
    if hostkey_method().is_some_and(|v| v.split(';').next() != Some("host-channel")) {
        return host_input::pointer(x, y, width, height, buttons, wheel,
            || hostpointer_request(x, y, width, height, buttons, wheel, None));
    }
    let ticket = host_ack_ticket()?;
    hostpointer_request(x, y, width, height, buttons, wheel, Some(ticket))?;
    wait_host_ack(ticket, "BXPTR_ACK")
}

fn host_ack_time(text: &str, marker: &str, ticket: u64) -> Option<u64> {
    text.split_inclusive('\n').find_map(|line| {
        let mut fields = line.strip_suffix('\n')?.split_whitespace();
        if fields.next()? != "HOSTINPUT_ACK" || fields.next()? != marker { return None; }
        let sequence = fields.next()?;
        if sequence.len() != 16 || !sequence.bytes().all(|b| b.is_ascii_hexdigit())
            || u64::from_str_radix(sequence, 16).ok()? == 0 { return None; }
        if fields.next()?.strip_prefix("ticket=")?.parse::<u64>().ok()? != ticket { return None; }
        let ns = fields.next()?.strip_prefix("ns=")?.parse::<u64>().ok()?;
        (ns != 0 && fields.next().is_none()).then_some(ns)
    })
}

fn wait_host_ack(ticket: u64, marker: &str) -> Result<u64, String> {
    loop {
        let text = std::fs::read_to_string("/proc/kmsg").map_err(|e| e.to_string())?;
        if let Some(ns) = host_ack_time(&text, marker, ticket) {
            if monotonic_ns().is_some_and(|now| i128::from(ns) <= now) { return Ok(ns); }
            return Err(String::from("host ACK is ahead of the guest clock"));
        }
        if case_ms_left() < 200 { return Err(std::format!("{marker} ticket={ticket}: case deadline")); }
        time::sleep_ms(5).map_err(|e| e.to_string())?;
    }
}

static HOSTSSH_SEQ: AtomicU64 = AtomicU64::new(0);

/// Ask the boot host to log in to this machine with its own OpenSSH client and
/// the operator's key (docs/suites/README.md, "Users & permissions"). The host
/// pins the host key `fingerprint`, which reaches it in this record over the
/// serial console, with strict host-key checking. `attempt` is `account` (a
/// deliberately wrong pinned key must be refused first) or `root` (root must be
/// refused first); either way the host then logs in as `user` and runs
/// `report <what it saw>` there. The case must check the guest state that
/// login leaves before it reports success.
pub fn hostssh(attempt: &str, addr: [u8; 4], port: u16, user: &str, fingerprint: &str) -> Result<u64, String> {
    let name_ok = user.bytes().next().is_some_and(|b| b.is_ascii_lowercase() || b == b'_')
        && user.len() <= 32
        && user.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-');
    let fingerprint_ok = fingerprint.strip_prefix("SHA256:")
        .is_some_and(|b64| !b64.is_empty() && b64.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/'));
    if !matches!(attempt, "account" | "root") || !name_ok || !fingerprint_ok {
        return Err(String::from("invalid host SSH request"));
    }
    if RECORD_FD.load(Ordering::Relaxed) < 0 || RECORDS.load(Ordering::Relaxed) >= RECORDS_PER_CASE {
        return Err(String::from("host SSH record unavailable"));
    }
    let seq = HOSTSSH_SEQ.fetch_add(1, Ordering::Relaxed);
    let [a, b, c, d] = addr;
    record("HOSTSSH", &std::format!("seq={seq} try={attempt} addr={a}.{b}.{c}.{d} port={port} user={user} fp={fingerprint}"));
    Ok(seq)
}

/// On ARM64 Parallels and VMware the keyboard is a USB device that the kernel's
/// xHCI worker attaches after PID 1 starts, and a key the host sends before then is
/// lost. Wait up to 5 s while `/proc/xhci/trace` says the controller is still
/// enumerating; a target without that file or controller does not wait.
fn usb_input_attached() -> Result<(), String> {
    let start = monotonic_ns();
    loop {
        let trace = std::fs::read_to_string("/proc/xhci/trace").unwrap_or_default();
        if !trace.contains("state=enumerating") {
            return Ok(());
        }
        if start.zip(monotonic_ns()).is_none_or(|(then, now)| now - then >= 5_000_000_000) {
            return Err(String::from("USB input still enumerating after 5 s"));
        }
        let _ = time::sleep_ms(20);
    }
}

#[path = "suite_values.rs"]
mod values;
use values::is_word;

/// Report a measured quantity of the running case: `SUITE <id> VALUE <category>/<case>
/// <name>=<number><unit>`, with ` expect=<low>..<high><unit>` when `expect` gives the
/// range the case accepts. `name` is lowercase words joined by '-' and `unit` lowercase
/// letters (or empty); a record with any other name or unit is not printed. Report the
/// quantities a case asserts on, a few per case, never one per loop iteration.
pub fn value(name: &str, number: i64, unit: &str, expect: Option<(i64, i64)>) {
    if let Some(rest) = values::format_value(name, number, unit, expect) {
        record("VALUE", &rest);
    }
}

/// Report that the running case starts waiting `ms` milliseconds on a sleep or timer:
/// `SUITE <id> WAIT <category>/<case> until=<ms> for=<ms> result=<name>`, `until` being
/// when the wait should end in CLOCK_MONOTONIC milliseconds and `result` the name of
/// the VALUE the case reports to say how the wait ended. `result` is a record word, as
/// a VALUE's name is; a record with any other is not printed.
pub fn wait_for(ms: u64, result: &str) {
    if !is_word(result) {
        return;
    }
    let now = monotonic_ns().map_or(0, |ns| (ns / 1_000_000) as u64);
    record("WAIT", &std::format!("until={} for={} result={result}", now + ms, ms));
}

/// The most expiry times one PULSES record carries.
pub const PULSES_MAX: usize = 32;

/// Report when a periodic timer of `every_us` fired, each in microseconds after it was
/// armed, and how late an expiry may be, `limit_us`: `SUITE <id> PULSES
/// <category>/<case> every=<us> limit=<us> at=<us>,<us>,...`. The first [`PULSES_MAX`]
/// times are printed.
pub fn pulses(every_us: i64, limit_us: i64, at_us: &[i64]) {
    let mut rest = std::format!("every={every_us} limit={limit_us} at=");
    for (i, at) in at_us.iter().take(PULSES_MAX).enumerate() {
        let _ = write!(rest, "{}{at}", if i == 0 { "" } else { "," });
    }
    record("PULSES", &rest);
}

/// End the boot splash, so the console's text has the screen: `KDSETMODE(KD_TEXT)`
/// on tty1 (`docs/console/contract.md`, sections 7 and 12), then wait, at most three
/// seconds, until `/proc/console/check` no longer reports the splash.
fn console_takes_screen() {
    const KDSETMODE: u64 = 0x4B3A;
    const KD_TEXT: u64 = 0;
    // `O_NOCTTY`: the open must not give the suite a controlling terminal.
    const O_NOCTTY: u32 = 0o400;
    if let Ok(fd) = fs::open("/dev/console", fs::O_RDWR | O_NOCTTY) {
        // SAFETY: KDSETMODE takes its mode by value.
        let _ = unsafe { crate::syscall::raw::syscall3(crate::syscall::nr::IOCTL, fd.raw(), KDSETMODE, KD_TEXT) };
        let _ = io::close(fd);
    }
    for _ in 0..30 {
        let splash = std::fs::read_to_string("/proc/console/check")
            .is_ok_and(|text| text.contains("the boot splash has the display"));
        if !splash {
            return;
        }
        let _ = time::sleep_ms(100);
    }
}

/// A suite: its id, title and categories, run in order.
pub struct Suite {
    pub id: &'static str,
    pub title: &'static str,
    pub categories: &'static [Category],
    pub case_limit_ms: u64,
    pub gui: bool,
    defer_display: bool,
    evidence_upload: bool,
    finalizer: Option<fn()>,
    setup: Option<fn()>,
    teardown: Option<fn() -> Result<(), String>>,
    case_observer: Option<fn(usize, usize, &str)>,
    #[cfg(target_arch = "x86_64")]
    judged_observer: Option<fn(&str, &JudgedFrame, bool)>,
}

pub const fn suite(id: &'static str, title: &'static str, categories: &'static [Category]) -> Suite {
    Suite { id, title, categories, case_limit_ms: DEFAULT_CASE_LIMIT_MS, gui: false, defer_display: false, evidence_upload: false, finalizer: None, setup: None, teardown: None, case_observer: None,
        #[cfg(target_arch = "x86_64")]
        judged_observer: None,
    }
}

impl Suite {
    /// Upload suite-owned evidence after cases and reclamation, before readiness.
    pub const fn with_finalizer(self, finalize: fn()) -> Suite {
        Suite { finalizer: Some(finalize), ..self }
    }

    /// Prepare suite-owned fixtures after a sequence's baseline or reset, after
    /// START and the before memory reading and before the first case, in the
    /// suite's own process, so its cases inherit them. A fixture's failure is
    /// the cases' to report. A diagnostic repeat (`BREENIX_SUITE_REPEAT`)
    /// prepares them before its repeated case instead.
    pub const fn with_setup(self, setup: fn()) -> Suite {
        Suite { setup: Some(setup), ..self }
    }

    /// Release suite-owned fixtures after the last case, before DONE and the
    /// after memory reading, so neither reading holds what the setup prepared
    /// for the cases. A failure is a `SUITE <id> ERROR teardown` line, which
    /// fails the suite.
    pub const fn with_teardown(self, teardown: fn() -> Result<(), String>) -> Suite {
        Suite { teardown: Some(teardown), ..self }
    }

    /// Observe the parent at the initial boundary and after each completed case.
    pub const fn with_case_observer(self, observe: fn(usize, usize, &str)) -> Suite {
        Suite { case_observer: Some(observe), ..self }
    }

    /// Export the verified judged snapshot outside the case's measured window.
    /// Native evidence consumers do not change the verdict or the stage's source.
    #[cfg(target_arch = "x86_64")]
    pub const fn with_judged_observer(self, observe: fn(&str, &JudgedFrame, bool)) -> Suite {
        Suite { judged_observer: Some(observe), ..self }
    }

    /// Hand the display to each isolated case; draw only between measured windows.
    pub const fn gui(self)->Suite {Suite{gui:true,..self}}

    /// Upload optional startup and final-panel observations through the shared route.
    /// Case assertions and judged-frame transport are independent of these panels.
    pub const fn with_evidence_upload(&self) -> Suite {
        Suite { evidence_upload: true, ..*self }
    }

    /// The same suite with a different per-case time limit.
    pub const fn case_limit_ms(self, ms: u64) -> Suite {
        Suite { case_limit_ms: ms, ..self }
    }

    /// Leave the console available to cases; take the display only for the final panel.
    /// The cases run on the console itself, so the run starts by ending the boot splash.
    pub const fn defer_display(self) -> Suite {
        Suite { defer_display: true, ..self }
    }

    /// Prepare the suite before any case starts. A failed setup has its own record.
    pub fn setup(&self, prepare: impl FnOnce() -> Result<(), String>) {
        if let Err(error) = prepare() {
            std::println!("SUITE {} SETUP FAIL reason={}", self.id, error.escape_default());
            std::process::exit(1);
        }
    }

    fn total(&self) -> usize { self.categories.iter().map(|category| category.cases.len()).sum() }

    /// The time limit of case `name` (`category/case`): its named allowance, else the suite's.
    fn limit_ms(&self, name: &str) -> u64 {
        let shared_allowances = NAMED_CASE_ALLOWANCES.iter();
        #[cfg(target_arch = "aarch64")]
        let mut allowances = ARM_BUSYBOX_CASE_ALLOWANCES.iter().chain(shared_allowances);
        #[cfg(not(target_arch = "aarch64"))]
        let mut allowances = shared_allowances;
        allowances
            .find(|&&(suite, case, _)| suite == self.id && case == name)
            .map_or(self.case_limit_ms, |&(_, _, limit)| limit)
    }

    /// Run the case `repeat_request` names its number of times before the suite starts,
    /// each run isolated and limited as the suite runs it, and report them on
    /// `SUITE_REPEAT <suite> <category>/<case>` lines, outside the suite's own records:
    /// each run that does not pass, then the totals. It measures how often an
    /// intermittent failure reproduces. A case whose runs emit suite records
    /// (VALUE and the like) is not one to repeat: those records would fall outside
    /// START..DONE.
    fn repeat(&self, name: &str, runs: u32, screen: &mut Screen, feed: &mut Feed) {
        let prefix = std::format!("SUITE_REPEAT {} {}", self.id, name);
        let Some(case) = self.categories.iter()
            .flat_map(|category| category.cases.iter().map(move |case| (category, case)))
            .find(|(category, case)| std::format!("{}/{}", category.id, case.id) == name)
            .map(|(_, case)| case)
        else {
            emit(&std::format!("{prefix} ERROR no such case"));
            return;
        };
        let limit_ms = self.limit_ms(name);
        let (mut passed, mut failed, mut skipped) = (0u32, 0u32, 0u32);
        for run in 1..=runs {
            match run_case(case, limit_ms, self.id, name, self.gui, screen, feed) {
                Outcome::Pass { .. } => passed += 1,
                Outcome::Fail { ms, msg } => {
                    failed += 1;
                    emit(&std::format!("{prefix} run={run} FAIL ms={ms} msg={msg}"));
                }
                Outcome::Skip { msg } => {
                    skipped += 1;
                    emit(&std::format!("{prefix} run={run} SKIP msg={msg}"));
                }
            }
            screen.judged = None;
            // A line per 10 runs keeps the boot driver's inactivity
            // deadline (`scripts/boot_progress.py`) from ending a long repeat of
            // passing runs.
            if run % 10 == 0 && run < runs {
                emit(&std::format!("{prefix} progress run={run} passed={passed} failed={failed} skipped={skipped}"));
            }
        }
        emit(&std::format!("{prefix} runs={runs} passed={passed} failed={failed} skipped={skipped}"));
    }

    /// Run the cases in manifest order, or argv's `--case category[/case]`,
    /// then leave the final panel up and idle. One-case START/DONE carry `only=`;
    /// a one-case run stops before any suite sequence and is not full-suite
    /// evidence. An unknown case or unusable argv ends in a failed DONE. Does not return.
    pub fn run(&self) -> ! {
        self.run_with_finalizer(|| {
            if let Some(finalize) = self.finalizer { finalize(); }
        })
    }

    /// Finish a suite-owned evidence producer after the cases and memory verdict,
    /// before publishing readiness to the boot driver or replacing this process.
    pub fn run_with_finalizer(&self, finalize: impl FnOnce()) -> ! {
        let scoped = scoped_gui(self.gui);
        let mut result_table_error = None;
        if scoped { result_table_error = start_scoped_runner().err(); }
        if self.gui {
            for category in self.categories {
                for case in category.cases {
                    let name = std::format!("{}/{}", category.id, case.id);
                    if let Err(error) = result::Accounting::new(self.id, &name, case.checks, case.collects) {
                        result_table_error = Some(std::format!("result table {name}: {error}"));
                        break;
                    }
                }
                if result_table_error.is_some() { break; }
            }
        }
        let args: Vec<String> = std::env::args().skip(1).collect();
        let mut only = None;
        let mut method = None;
        let mut usable_args = true;
        let mut pairs = args.chunks_exact(2);
        for pair in &mut pairs {
            match pair[0].as_str() {
                "--case" if only.is_none() => only = Some(pair[1].as_str()),
                "--hostkeys" if method.is_none() => method = Some(pair[1].as_str()),
                _ => usable_args = false,
            }
        }
        usable_args &= pairs.remainder().is_empty();
        if let Some(value) = method { let _ = HOSTKEY_METHOD.set(value.to_string()); }
        let names: Vec<String> = self.categories.iter().flat_map(|category| {
            category.cases.iter().map(move |case| std::format!("{}/{}", category.id, case.id))
        }).collect();
        let error = if !usable_args {
            Some(std::format!("expected [--case <category>[/<case>]] [--hostkeys <method>], found {:?}", args))
        } else if result_table_error.is_some() {
            result_table_error
        } else {
            only.filter(|name| !names.iter().any(|valid| valid == name) && !self.categories.iter().any(|c| c.id == *name))
                .map(|name| std::format!("unknown case {}; valid ids: {}", name, names.join(", ")))
        };
        // An invalid selection is one failure; a category counts its cases.
        let total = if error.is_some() { 1 } else {
            names.iter().filter(|name| only.is_none_or(|selected| name.as_str() == selected || name.starts_with(&std::format!("{selected}/")))).count()
        };
        let suffix = only.map_or(String::new(), |name| std::format!(" only={name}"));
        let mut states: Vec<Vec<State>> = self.categories.iter()
            .map(|category| category.cases.iter().map(|_| State::Pending).collect())
            .collect();
        let mut screen = if self.defer_display {
            console_takes_screen();
            Screen::empty()
        } else {
            Screen::open(self.gui, self.id == "gpu")
        };
        if self.gui && self.defer_display && self.categories.iter().any(|c| c.cases.iter().any(|case| case.supervisor.is_some())) {
            screen = Screen::open(false, self.id == "gpu");
            // Deferred suites keep their existing quiet case execution, including
            // inner scenarios that start a supervisor inside the case.
            screen.live = false;
        }
        // Final text-panel storage belongs in both memory samples. Each reason
        // already has the serial MSG_MAX bound; keep its slot for the panel's life.
        let textual = !screen.gui && (screen.fb.is_some() || self.defer_display);
        let mut panel_reasons = panel_reason_storage(&states, textual);
        let pace_ms = if screen.gui {crate::suite_stage::init(self)} else {0};
        let proof = intent::configured(self.id);
        let intent_pace_ms = if proof { intent::pace_ms() } else { 0 };
        let title = std::format!("BREENIX / {} SUITE", self.title.to_uppercase());
        let subtitle = match only {
            Some(name) => std::format!("suite {}: selection {name} (not full-suite evidence)", self.id),
            None => std::format!("suite {}: {} cases in {} categories", self.id, self.total(), self.categories.len()),
        };
        let mut counts = Counts::default();
        let mut feed = Feed::default();
        // A one-case run, or one whose arguments could not be read, is not part of a sequence.
        let place = if only.is_none() && error.is_none() { sequence::read(self.id) } else { None };
        if let Some((ids, index)) = &place {
            sequence::prepare(ids, *index, total);
        }
        let mut setup = self.setup.filter(|_| error.is_none());
        if let Some((name, runs)) = repeat_request(option_env!("BREENIX_SUITE_REPEAT"), self.id).filter(|_| error.is_none()) {
            // A diagnostic repeat runs its case before START, with the fixtures.
            if let Some(prepare) = setup.take() {
                prepare();
            }
            self.repeat(name, runs, &mut screen, &mut feed);
        }
        let suite_start = monotonic_ns();

        let pace_suffix = if pace_ms > 0 { std::format!(" pace_ms={pace_ms}") } else { String::new() };
        emit(&start_record(self.id, total, &suffix, &pace_suffix, proof));
        if let Some(message) = &error {
            emit(&std::format!("SUITE {} ERROR {}", self.id, message));
            emit(&std::format!("SUITE {} DONE passed=0 failed=1 skipped=0 total={}{}", self.id, total, suffix));
            if scoped { process::exit(1); }
            if self.defer_display { screen = Screen::open(false, self.id == "gpu"); }
            screen.draw(self, &title, &subtitle, &states, Verdict::Failed(message), &feed, only);
            idle(&mut screen, &feed);
        }
        // The desktop gui-apps subreaper owns the boot's GUI workload, even for a selection.
        // Nested runner fixtures share the machine and cannot own its free-frame delta.
        // Their memory record measures that scope, without claiming a full run.
        let recording = scoped && self.id == "gui-apps" || only.is_none() && process::getpid().is_ok_and(|pid| pid.raw() == 1);
        screen.prepare();
        // Count the text renderer's persistent font tables and presentation state
        // in both memory samples, just as the GPU and GUI views warm before sampling.
        if screen.fb.is_some() {
            screen.draw(self, &title, &subtitle, &states, Verdict::Running("starting"), &feed, only);
        }
        let mut evidence = self.evidence_upload.then(|| evidence::Upload::new(self.id,
            evidence_route(self.id, place.as_ref().is_some_and(|(ids, _)| ids.len() > 1))));
        if let Some(upload) = &mut evidence {
            match native_evidence_budget() {
                Ok(budget) => upload.set_bound(budget.limit(), evidence_check),
                Err(error) => { emit(&format!("SUITE {} ERROR evidence budget: {error}", self.id)); process::exit(1); }
            }
        }
        if let Some(upload) = &mut evidence {
            emit(&upload.capture("startup", evidence_scanout, evidence_transfer));
        }
        // Match the retired ownership boundary at the end. The warm-up leaves
        // only the bound scanout; no stage owner freed later can subsidize a leak.
        let baseline_ready = if recording && screen.gui {
            match crate::suite_stage::retire() {
                Ok(()) => true,
                Err(error) => {
                    emit(&std::format!("SUITE {} ERROR memory baseline retirement: {}", self.id, error));
                    false
                }
            }
        } else { true };
        if recording && self.gui { crate::suite_stage::memory_owners("before"); }
        let mut before_census = None;
        let before = if recording && baseline_ready {
            memory_sample(self.id, "before", &mut before_census)
        } else {
            None
        };
        // After the before reading, as the teardown comes before the after
        // reading: the fixtures fall in neither reading, so neither offsets
        // memory the cases kept (DEV-357(4)(a)).
        if let Some(prepare) = setup {
            prepare();
        }
        if recording && screen.gui {
            crate::suite_stage::init(self);
            screen.prepare();
        }
        if let Some(observe) = self.case_observer { observe(0, total, ""); }
        let mut done = 0;
        for (c, category) in self.categories.iter().enumerate() {
            if only.is_none() && category.idle_before_ms > 0 {
                let progress = std::format!("Idle {} ms before {}", category.idle_before_ms, category.id);
                screen.draw(self, &title, &subtitle, &states, Verdict::Running(&progress), &feed, only);
                let _ = time::sleep_ms(IDLE_SETTLE_MS);
                emit(&std::format!("SUITE_IDLE {} {} begin ms={}", self.id, category.id, category.idle_before_ms));
                let _ = time::sleep_ms(category.idle_before_ms);
                emit(&std::format!("SUITE_IDLE {} {} end", self.id, category.id));
                let _ = time::sleep_ms(IDLE_SETTLE_MS);
            }
            for (k, case) in category.cases.iter().enumerate() {
                let name = std::format!("{}/{}", category.id, case.id);
                if only.is_some_and(|selected| selected != name && selected != category.id) { continue; }
                states[c][k] = State::Running;
                let progress = std::format!("Running {}/{} ({} of {})", category.id, case.id, done + 1, total);
                feed.start(&name);
                screen.draw(self, &title, &subtitle, &states, Verdict::Running(&progress), &feed, only);

                let limit_ms = self.limit_ms(&name);
                let mut outcome = run_case(case, limit_ms, self.id, &name, self.gui, &mut screen, &mut feed);
                if let Some(error) = screen.stage_error.take() { outcome = with_note(outcome, &error); }
                let picture_hash = frame_hash(screen.judged.as_deref());
                let intent_picture = if proof { screen.judged.clone() } else { None };
                // Share ownership with the native observer until the final outcome is known.
                #[cfg(target_arch = "x86_64")]
                let observed_frame = self.judged_observer.and(screen.judged.clone());
                // Non-GUI suites retain no runner-owned pixels between cases.
                if !screen.gui { screen.judged = None; }
                let make_line = |outcome: &Outcome| match outcome {
                    Outcome::Pass { ms } => std::format!("SUITE {} CASE {} PASS ms={}{}", self.id, name, ms, picture_hash),
                    Outcome::Fail { ms, msg } => std::format!("SUITE {} CASE {} FAIL ms={}{} msg={}", self.id, name, ms, picture_hash, msg),
                    Outcome::Skip { msg } => std::format!("SUITE {} CASE {} SKIP msg={}", self.id, name, msg),
                };
                let mut line = make_line(&outcome);
                if screen.gui {
                    // Use the exact emitted VALUE records, not the best-effort live pipe.
                    let readings = match collect_values(self.id, &name) {
                        Ok(values) => values,
                        Err(error) => { outcome = with_note(outcome, &error); line = make_line(&outcome); Vec::new() }
                    };
                    let readings = readings.as_slice();
                    let fps=readings.iter().rev().find(|v|v.name=="composites-per-second").and_then(|v|u32::try_from(if v.unit=="millihertz" {v.number/1000} else {v.number}).ok());
                    let input = collect_input();
                    let recorded = input.and_then(|input| crate::suite_stage::record(&line,&outcome,screen.judged.take(),screen.timing.take(),fps,readings,limit_ms,input));
                    let result = recorded.and_then(|()| crate::suite_stage::completed()).and_then(|()| if done + 1 == total {crate::suite_stage::finale()} else {Ok(())});
                    if let Err(error) = result {
                        outcome = with_note(outcome, &error);
                        line = make_line(&outcome);
                        screen.stage_result(crate::suite_stage::record(&line,&outcome,None,None,fps,readings,limit_ms,None));
                        screen.stage_result(crate::suite_stage::redraw());
                    }
                }
                #[cfg(target_arch = "x86_64")]
                if let (Some(observe), Some(frame)) = (self.judged_observer, observed_frame.as_deref()) {
                    observe(&name, frame, matches!(outcome, Outcome::Fail { .. }));
                }
                states[c][k] = publish_outcome(
                    &mut counts, &line, outcome,
                    ReasonPanels { gui: screen.gui, text: screen.fb.is_some(), deferred: self.defer_display },
                    emit,
                );
                done += 1;
                if let Some(slot) = panel_reasons.get_mut(c).and_then(|v| v.get_mut(k)) { retain_panel_reason(&mut states[c][k], slot); }
                for checkpoint in screen::collect(self.id, &name) { screen::emit(&checkpoint); }
                screen::upload_pending(self.id, &name);
                if let Some(picture) = intent_picture.as_deref() {
                    intent::show(self.id, &name, picture, intent_pace_ms);
                    screen::upload_pending(self.id, &name);
                    if screen.gui { let _ = crate::suite_stage::redraw(); }
                }
                if self.gui && case.supervisor.is_some() {
                    screen.draw(self, &title, &subtitle, &states, Verdict::Running(&progress), &feed, only);
                }
                if let Some(observe) = self.case_observer { observe(done, total, &name); }
                if place.is_some() { sequence::progress_after(done); }
            }
        }
        if let Some(teardown) = self.teardown {
            if let Err(error) = teardown() {
                emit(&std::format!("SUITE {} ERROR teardown {}", self.id, error));
            }
        }
        emit(&std::format!("SUITE {} DONE passed={} failed={} skipped={} total={}{}",
            self.id, counts.passed, counts.failed, counts.skipped, total, suffix));
        // The graphical finale owns its readings. The runner's live transport
        // has no consumer after the last case; release its buffers at their owner.
        if screen.gui { feed = Feed::default(); }
        let reclaimed = !recording || {
            // Each case's processes were swept after it; any left since go now.
            let _ = sweep_for_role(self.gui);
            let retired = if screen.gui {
                crate::suite_stage::memory_owners("finale");
                let result = crate::suite_stage::retire();
                crate::suite_stage::memory_owners("retired");
                result
            } else { Ok(()) };
            let display = retired.and_then(|()| if screen.gpu.is_some() { gpu_screen::await_console() } else { Ok(()) });
            let mut after_census = None;
            let after = match display {
                Ok(()) => memory_sample(self.id, "after", &mut after_census),
                Err(error) => {
                    emit(&std::format!("SUITE {} ERROR memory {}", self.id, error));
                    None
                }
            };
            if self.gui { crate::suite_stage::memory_owners("after"); }
            if let (Some(before), Some(after)) = (before.as_ref(), after.as_ref()) {
                emit(&memory_record::verdict_detail(self.id, before, after));
            }
            let (line, reclaimed) = memory_record::verdict(self.id, before.as_ref(), after.as_ref());
            emit(&line);
            if self.id == "gui-apps" {
                use crate::gpu::abi::test_control::resident_census as op;
                let action = if reclaimed { op::DISCARD } else { op::REPORT };
                let status = gui_memory_census(action);
                if !reclaimed {
                    if status < 0 {
                        let errno = -status;
                        emit(&std::format!("SUITE_MEMORY_PID gui-apps report unavailable=1 errno={errno}"));
                    }
                    for (phase, result) in [("before", before_census), ("after", after_census)] {
                        match result {
                            Some(status) if status < 0 => {
                                let errno = -status;
                                emit(&std::format!("SUITE_MEMORY_PID gui-apps {phase} unavailable=1 errno={errno}"));
                            }
                            None => emit(&std::format!("SUITE_MEMORY_PID gui-apps {phase} unavailable=1 reason=not-sampled")),
                            Some(_) => {}
                        }
                    }
                }
            }
            if !reclaimed {
                memory_failure_detail(self.id);
                sequence::record_memory_failure(self.id);
            }
            reclaimed
        };

        let mut summary = std::format!("{} passed, {} failed, {} skipped of {}",
            counts.passed, counts.failed, counts.skipped, total);
        if !reclaimed { summary.push_str("; memory not reclaimed"); }
        let verdict = if counts.failed == 0 && reclaimed { Verdict::Passed(&summary) } else { Verdict::Failed(&summary) };
        let ms = ms_since(suite_start);
        emit(&std::format!("SUITE {} ELAPSED ms={}", self.id, ms));
        finalize();
        feed.finish(std::format!("DONE {}.{} s", ms / 1000, ms % 1000 / 100));
        // A nested runner leaves the outer suite's display alone. The desktop
        // gui-apps child owns the final panel because init only supervises it.
        if !scoped || self.id == "gui-apps" {
            if self.defer_display { screen = Screen::open(false, self.id == "gpu"); }
            if !screen.gui { screen.draw(self, &title, &subtitle, &states, verdict, &feed, only); }
            if let Some(upload) = &mut evidence {
                emit(&upload.capture("suite-final-panel", evidence_scanout, evidence_transfer));
            }
        }
        if scoped {
            if place.is_some() && !sequence::is_member() {
                emit(&std::format!("SUITE_SEQUENCE READY {}", self.id));
                sequence::finish();
            }
            process::exit(if counts.failed == 0 && reclaimed { 0 } else { 1 });
        }
        // A one-case boot stops here, before a sequence's next suite.
        if only.is_some() { idle(&mut screen, &feed); }
        if let Err(error) = hand_off_text_panel(&screen, place.as_ref()) {
            emit(&std::format!("SUITE {} ERROR display handoff: {}", self.id, error));
            idle(&mut screen, &feed);
        }
        emit(&std::format!("SUITE_SEQUENCE READY {}", self.id));
        // In a sequence the next suite replaces this one as PID 1 (`sequence::finish`);
        // the last keeps its final panel, as a suite booted alone does.
        if place.is_some() { sequence::finish(); }
        idle(&mut screen, &feed)
    }
}

fn start_record(id: &str, total: usize, suffix: &str, pace_suffix: &str, proof: bool) -> String {
    let proof_suffix = if proof && matches!(id, "gpu" | "breengel") { " screen_proof=on" } else { "" };
    std::format!("SUITE {id} START cases={total}{suffix}{pace_suffix}{proof_suffix}")
}

// Launcher-supplied HTTP route.
fn evidence_route(suite: &str, sequence: bool) -> Result<Option<evidence::Route>, String> {
    use std::io::Read;
    let file = match std::fs::File::open("/etc/breenix/evidence-route") {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("route-read".into()),
    };
    let mut text = String::new();
    file.take((evidence::MAX_ROUTE + 1) as u64).read_to_string(&mut text).map_err(|_| "route-read")?;
    evidence::Route::parse(&text, suite, sequence).map(Some)
}

/// Read the suite's intent-picture configuration.
pub fn screen_proof_enabled(suite: &str) -> bool { intent::configured(suite) }

/// Upload a bounded diagnostic using the launcher's private evidence route.
/// The host counts it in the existing per-boot budget and seals it before final.
pub fn upload_diagnostic(suite: &str, label: &str, data: &[u8]) -> Result<String, String> {
    if label.is_empty() || label.len() > 64 || !label.as_bytes()[0].is_ascii_lowercase()
        || !label.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') {
        return Err("diagnostic-label".into());
    }
    if data.is_empty() || data.len() > evidence::MAX_UPLOAD { return Err("upload-bound".into()); }
    let multiple = sequence::read(suite).is_some_and(|(ids, _)| ids.len() > 1);
    let route = evidence_route(suite, multiple)?.ok_or("diagnostic-route-absent")?;
    let digest = libbreenix::crypto::sha256::sha256(data);
    evidence_transfer(&route, &std::format!("{}/diagnostics/{label}", route.path), data, digest)?;
    let hex: String = digest.iter().map(|b| std::format!("{b:02x}")).collect();
    Ok(std::format!("bytes={} sha256={hex}", data.len()))
}

fn evidence_scanout() -> Result<evidence::Observation, String> {
    use crate::window::abi::Plain;
    // CAPS initializes a lazily started GPU before CURRENT_MODE is available.
    let (result, _) = crate::gpu::caps();
    if result != 0 { return Err("gpu-caps".into()); }
    let mode = crate::gpu::current_mode().map_err(|_| "current-mode")?;
    let size = evidence::pixel_size(mode.width, mode.height)?;
    let mut pixels = Vec::new();
    pixels.try_reserve_exact(size).map_err(|_| "allocation")?;
    pixels.resize(size, 0);
    let mut observation = evidence::Observation { width: mode.width, height: mode.height, pixels, record: [0; 1024] };
    let mut readback = crate::window::abi::Readback::ZERO;
    readback.dst = observation.pixels.as_mut_ptr() as u64;
    readback.dst_len = size as u64;
    readback.record = observation.record.as_mut_ptr() as u64;
    readback.record_len = 1024;
    crate::window::readback(&mut readback).map_err(|_| "scanout-readback")?;
    if !crate::window::validate_scanout_observation(
        &observation.record, mode.width, mode.height, crate::window::ObservationKind::Plain,
    ) {
        return Err("scanout-observation".into());
    }
    Ok(observation)
}

fn native_evidence_budget() -> Result<&'static evidence_budget::Budget, String> {
    static BUDGET: std::sync::OnceLock<Result<evidence_budget::Budget, String>> = std::sync::OnceLock::new();
    BUDGET.get_or_init(|| {
        let suite = std::env::args().next().and_then(|s| s.rsplit('/').next()?.strip_prefix("suite-").map(str::to_owned)).unwrap_or_default();
        let mut limit = evidence_budget::LEGACY_TOTAL;
        if screen_proof_enabled(&suite) && crate::gpu::caps().1.backend == crate::gpu::abi::backend::GK208 {
            let (status, catalogue) = crate::gpu::modes();
            if status != 0 { return Err("evidence-modes".into()); }
            let modes: Vec<_> = catalogue.mode_list().map(|(_, m)| [m.width, m.height, m.scale]).collect();
            limit = evidence_budget::limit(&suite, &modes, 1)?;
        }
        Ok(evidence_budget::Budget::new(limit))
    }).as_ref().map_err(Clone::clone)
}

/// Check a complete record before sending its first part.
pub fn evidence_check(bytes: usize) -> Result<(), String> { native_evidence_budget()?.check(bytes) }
/// Reserve attempted wire bodies across native, SCR1 and diagnostic senders.
/// An ambiguous network failure retains its reservation instead of retrying it.
pub fn evidence_reserve(bytes: usize) -> Result<(), String> { native_evidence_budget()?.reserve(bytes) }

fn evidence_transfer(route: &evidence::Route, path: &str, data: &[u8], digest: [u8; 32]) -> Result<(), String> {
    evidence_reserve(data.len())?;
    use libbreenix::{dns, socket};
    use libbreenix::syscall::{nr, raw};
    // Static policy needs no DHCP lease; DHCP still waits for acquisition.
    let mut ready = false;
    for attempt in 0..=200 {
        if std::fs::read_to_string("/proc/net/pnp").is_ok_and(|s| {
            s.lines().any(|l| l == "#MANUAL" || l.starts_with("bootserver "))
        }) {
            ready = true;
            break;
        }
        if attempt == 200 { break; }
        let delay = libbreenix::types::Timespec { tv_sec: 0, tv_nsec: 100_000_000 };
        evidence::syscall_result("lease-wait", unsafe {
            raw::syscall2(nr::NANOSLEEP, &delay as *const _ as u64, 0) as i64
        })?;
    }
    evidence::lease_ready(ready)?;
    let ip = match route.host.parse::<std::net::Ipv4Addr>() {
        Ok(address) => address.octets(),
        Err(_) => dns::resolve_auto(&route.host).map_err(|_| "route-resolution")?.addr,
    };
    // Keep the raw errno here: the typed socket wrappers remap unknown values.
    let fd = libbreenix::types::Fd::from_raw(evidence::syscall_result("socket", unsafe {
        raw::syscall3(nr::SOCKET, socket::AF_INET as u64, socket::SOCK_STREAM as u64, 0) as i64
    })?);
    let result = (|| {
        let address = socket::SockAddrIn::new(ip, route.port);
        evidence::syscall_result("connect", unsafe {
            raw::syscall3(nr::CONNECT, fd.raw(), &address as *const _ as u64,
                core::mem::size_of::<socket::SockAddrIn>() as u64) as i64
        })?;
        let digest: String = digest.iter().map(|b| std::format!("{b:02x}")).collect();
        let header = std::format!("PUT {path} HTTP/1.1\r\nHost: {}\r\nContent-Length: {}\r\nX-Content-SHA256: {digest}\r\nConnection: close\r\n\r\n", route.authority, data.len());
        for bytes in [header.as_bytes(), data] {
            let mut offset = 0;
            while offset < bytes.len() {
                let part = &bytes[offset..(offset+65536).min(bytes.len())];
                let n = evidence::syscall_result("send", unsafe {
                    raw::syscall3(nr::WRITE, fd.raw(), part.as_ptr() as u64, part.len() as u64) as i64
                })? as usize;
                if n == 0 { return Err("send-stopped".into()); }
                offset += n;
            }
        }
        let mut response = [0u8; 4096];
        let mut used = 0;
        while used < response.len() && !response[..used].windows(4).any(|w| w == b"\r\n\r\n") {
            let mut fds = [io::PollFd::new(fd, io::poll_events::POLLIN)];
            let timeout = libbreenix::types::Timespec { tv_sec: 10, tv_nsec: 0 };
            if evidence::syscall_result("response-poll", unsafe {
                raw::syscall5(nr::PPOLL, fds.as_mut_ptr() as u64, fds.len() as u64,
                    &timeout as *const _ as u64, 0, 0) as i64
            })? == 0 { return Err("response-timeout".into()); }
            let n = evidence::syscall_result("response-read", unsafe {
                raw::syscall3(nr::READ, fd.raw(), response[used..].as_mut_ptr() as u64,
                    (response.len()-used) as u64) as i64
            })? as usize;
            if n == 0 { break; }
            used += n;
        }
        let response = &response[..used];
        if !response.starts_with(b"HTTP/1.1 200 ") || !response.windows(4).any(|w| w == b"\r\n\r\n") {
            return Err("http-status".into());
        }
        Ok(())
    })();
    let _ = io::close(fd);
    result
}

/// Resolve the text view's ownership while its handles are still alive, before
/// exec reclaims them. The final suite keeps its panel on the display.
fn hand_off_text_panel(screen: &Screen, place: Option<&(Vec<String>, usize)>) -> Result<(), String> {
    if screen.fb.is_some() && place.is_some_and(|(ids, index)| *index + 1 < ids.len()) {
        gpu_screen::await_console()?;
    }
    Ok(())
}

#[path = "suite_outcome.rs"]
mod outcome;
use outcome::{publish_outcome, Counts, ReasonPanels};
pub(super) use outcome::{Outcome, State};

/// Print a settled memory sample as `SUITE <id> MEMORY <when> ...`, or an ERROR
/// line saying why it could not be read.
fn memory_sample(id: &str, when: &str, census_status: &mut Option<i64>) -> Option<memory_record::Sample> {
    match memory_record::settled() {
        Ok(sample) => {
            if id == "gui-apps" {
                use crate::gpu::abi::test_control::resident_census as op;
                let action = if when == "before" { op::BEFORE } else { op::AFTER };
                *census_status = Some(gui_memory_census(action));
            }
            emit(&sample.record(id, when));
            for line in sample.slack_records(id, when) {
                emit(&line);
            }
            memory_heap_detail(id, when);
            Some(sample)
        }
        Err(why) => {
            emit(&std::format!("SUITE {id} ERROR memory {when}: {}", plain(&why)));
            None
        }
    }
}

/// The kernel heap's shape beside each reading, before and after alike: its
/// live bytes and frames, the spans mapped and unmapped, the vmap blocks,
/// and each span arena's spans, kept empty span and bytes (DEV-141(3)). The
/// free count sees heap growth only a span at a time, so these lines say
/// whether a shortfall is a span mapped, kept or filled between the readings.
fn memory_heap_detail(id: &str, when: &str) {
    match std::fs::read_to_string("/proc/breenix/kmem") {
        Ok(kmem) => {
            for line in kmem.lines().filter(|line| ["heap_", "span_", "vmap_"].iter().any(|name| line.starts_with(name))) {
                emit(&std::format!("SUITE_MEMORY_DETAIL {id} {when} kmem {line}"));
            }
        }
        Err(error) => emit(&std::format!("SUITE_MEMORY_DETAIL {id} {when} kmem unavailable={error}")),
    }
}

fn gui_memory_census(action: u64) -> i64 {
    use crate::gpu::abi::{test_control::{resident_census as op, RESIDENT_CENSUS}, SYS_TEST_CONTROL};
    let call = || {
        // SAFETY: this operation passes only a scalar action and has no user buffer.
        unsafe { crate::syscall::raw::syscall3(SYS_TEST_CONTROL, u64::from(RESIDENT_CENSUS), action, 0) as i64 }
    };
    if matches!(action, op::BEFORE | op::AFTER) {
        // The aggregate sample is already settled. Give transient lock holders a
        // chance to finish without waiting for a lock or arming a retry timer.
        const MAX_RETRIES: usize = 3;
        for _ in 0..MAX_RETRIES {
            let status = call();
            if status != -(crate::errno::Errno::EAGAIN as i64) {
                return status;
            }
            let _ = process::yield_now();
        }
    }
    call()
}

/// Capture ownership only after the settled reclamation verdict fails.
fn memory_failure_detail(id: &str) {
    match std::fs::read_to_string("/proc/breenix/frames") {
        Ok(frames) => {
            for line in frames.lines() {
                emit(&std::format!("SUITE_MEMORY_DETAIL {id} after {line}"));
            }
        }
        Err(error) => emit(&std::format!("SUITE_MEMORY_DETAIL {id} after unavailable={error}")),
    }
    // The heap's slab classes, magazines and depot: frames the heap holds
    // with no live object show here and not in the frame owners (DEV-139).
    match std::fs::read_to_string("/proc/breenix/kmem") {
        Ok(kmem) => {
            for line in kmem.lines() {
                emit(&std::format!("SUITE_MEMORY_DETAIL {id} after kmem {line}"));
            }
        }
        Err(error) => emit(&std::format!("SUITE_MEMORY_DETAIL {id} after kmem unavailable={error}")),
    }
}

/// Write one serial line with a single write, so it is never split, starting with
/// a newline so it always begins a line of its own.
pub(super) fn emit(line: &str) { emit_to(transcript_output(), line) }

fn emit_to(fd: Fd, line: &str) { emit_through(&mut SystemIo, fd, line) }

/// `emit_to` through `sys`.
fn emit_through(sys: &mut impl RecordIo, fd: Fd, line: &str) {
    let mut bytes = Vec::with_capacity(line.len() + 2);
    bytes.push(b'\n');
    bytes.extend_from_slice(line.as_bytes());
    bytes.push(b'\n');
    write_record_through(sys, fd, &bytes);
}

/// Write one whole record to `fd`, or stop this process saying why
/// (`record_write_failed`): a record lost on the way to the host must not look like
/// a run that went quiet (DEV-138).
pub(super) fn write_record(fd: Fd, bytes: &[u8]) { write_record_through(&mut SystemIo, fd, bytes) }

/// `write_record` through `sys`.
fn write_record_through(sys: &mut impl RecordIo, fd: Fd, bytes: &[u8]) {
    if let Err(error) = write_record_with(|rest| sys.write(fd, rest), bytes) {
        record_write_failed(sys, fd, error);
    }
}

/// Where `record_write_failed` can report a lost record, besides stderr.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sink {
    /// `/dev/console`, which reaches serial; root's.
    Console,
    /// `/dev/tty`, the caller's controlling terminal.
    Terminal,
}

/// The system calls a record write and its failure report make, which a
/// host test replaces (`record_write_tests`).
trait RecordIo {
    fn write(&mut self, fd: Fd, bytes: &[u8]) -> Result<usize, Error>;
    /// Open `sink` for writing; no descriptor when it cannot be opened.
    fn open(&mut self, sink: Sink) -> Option<Fd>;
    fn close(&mut self, fd: Fd);
    /// Whether writes to `fd` are thrown away (the null device).
    fn discards(&mut self, fd: Fd) -> bool;
    fn exit(&mut self, status: i32) -> !;
}

/// The running process's own system calls.
struct SystemIo;

impl RecordIo for SystemIo {
    fn write(&mut self, fd: Fd, bytes: &[u8]) -> Result<usize, Error> { io::write(fd, bytes) }
    fn open(&mut self, sink: Sink) -> Option<Fd> {
        // `O_NOCTTY`, as `console_takes_screen` opens the console.
        const O_NOCTTY: u32 = 0o400;
        match sink {
            Sink::Console => fs::open("/dev/console", fs::O_WRONLY | O_NOCTTY).ok(),
            Sink::Terminal => fs::open("/dev/tty", fs::O_WRONLY).ok(),
        }
    }
    fn close(&mut self, fd: Fd) { let _ = io::close(fd); }
    fn discards(&mut self, fd: Fd) -> bool {
        const S_IFMT: u32 = 0o170000;
        let identity = |stat: fs::Stat| (stat.st_mode & S_IFMT, stat.st_rdev);
        let Ok(target) = fs::fstat(fd) else { return false };
        let Ok(null) = fs::open("/dev/null", fs::O_WRONLY) else { return false };
        let null_identity = fs::fstat(null).map(identity);
        let _ = io::close(null);
        null_identity.is_ok_and(|null| null == identity(target))
    }
    fn exit(&mut self, status: i32) -> ! { process::exit(status) }
}

/// Write `bytes` whole with `write`, going on after a short write and
/// retrying an interrupted one. A refused write, or one that takes 0 bytes,
/// is the error.
fn write_record_with(mut write: impl FnMut(&[u8]) -> Result<usize, Error>, mut bytes: &[u8]) -> Result<(), Error> {
    while !bytes.is_empty() {
        match write(bytes) {
            Ok(0) => return Err(Error::Os(crate::errno::Errno::EIO)),
            Ok(n) => bytes = &bytes[n.min(bytes.len())..],
            Err(Error::Os(crate::errno::Errno::EINTR)) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// A record could not be written. Say so on the first sink that takes the
/// line: the console device (root's, and on serial), the controlling
/// terminal, or stderr when it is neither the failed descriptor nor the null
/// device. Then exit with `RECORD_WRITE_FAILED_STATUS`, which still names the
/// cause to whoever waits when no sink took the line. As PID 1 that ends the
/// run where the failure happened. It does not allocate, since the
/// sequence's records are written without allocating.
fn record_write_failed(sys: &mut impl RecordIo, fd: Fd, error: Error) -> ! {
    let Error::Os(errno) = error;
    let mut buf = [0u8; 128];
    let line = record_failure_line(&mut buf, fd.raw(), errno as i64);
    fn opened(sys: &mut impl RecordIo, sink: Sink, line: &[u8]) -> bool {
        sys.open(sink).is_some_and(|out| {
            let written = write_record_with(|rest| sys.write(out, rest), line).is_ok();
            sys.close(out);
            written
        })
    }
    // Stderr last, and only when it is not the descriptor that failed or the
    // null device, where a case process's stderr goes.
    let _ = opened(sys, Sink::Console, line)
        || opened(sys, Sink::Terminal, line)
        || (fd != Fd::STDERR
            && !sys.discards(Fd::STDERR)
            && write_record_with(|rest| sys.write(Fd::STDERR, rest), line).is_ok());
    sys.exit(RECORD_WRITE_FAILED_STATUS)
}

/// The exit status of a process that stopped because a record could not be
/// written. It is neither 0 nor a failing suite's 1, so whoever waits for the
/// process can name the cause when no line reached any sink: the runner fails
/// a case that exits with it saying so (`exit_status_message`).
const RECORD_WRITE_FAILED_STATUS: i32 = 117;

/// The line `record_write_failed` prints, built in `buf` without allocating.
fn record_failure_line(buf: &mut [u8; 128], fd: u64, errno: i64) -> &[u8] {
    fn put(buf: &mut [u8], at: &mut usize, bytes: &[u8]) {
        let take = bytes.len().min(buf.len() - *at);
        buf[*at..*at + take].copy_from_slice(&bytes[..take]);
        *at += take;
    }
    fn number(buf: &mut [u8], at: &mut usize, mut value: u64) {
        let mut digits = [0u8; 20];
        let mut start = digits.len();
        loop {
            start -= 1;
            digits[start] = b'0' + (value % 10) as u8;
            value /= 10;
            if value == 0 {
                break;
            }
        }
        put(buf, at, &digits[start..]);
    }
    let mut at = 0;
    put(buf, &mut at, b"\nSUITE_RECORD_WRITE_FAILED fd=");
    number(buf, &mut at, fd);
    put(buf, &mut at, b" errno=");
    number(buf, &mut at, errno.unsigned_abs());
    put(buf, &mut at, b": the suite runner stops\n");
    &buf[..at]
}

/// The longest message a serial line carries.
const MSG_MAX: usize = 160;

/// A message fit for a serial line: one line, plain spacing, at most `MSG_MAX` bytes.
fn plain(msg: &str) -> String {
    let mut out = String::new();
    for word in msg.split_whitespace() {
        if !out.is_empty() { out.push(' '); }
        out.push_str(word);
    }
    if out.len() > MSG_MAX {
        let mut end = MSG_MAX;
        while !out.is_char_boundary(end) { end -= 1; }
        out.truncate(end);
    }
    if out.is_empty() { out.push_str("no reason given"); }
    out
}

/// The case of suite `suite` that a build-time repeat names, and how many times to
/// run it: `spec` is `BREENIX_SUITE_REPEAT`, `<suite>:<category>/<case>:<runs>`.
/// Another suite's case, an absent or malformed spec, or a count below one asks
/// for no repeat.
fn repeat_request<'a>(spec: Option<&'a str>, suite: &str) -> Option<(&'a str, u32)> {
    let mut parts = spec?.split(':');
    let (id, name, runs) = (parts.next()?, parts.next()?, parts.next()?.parse().ok()?);
    (parts.next().is_none() && id == suite && name.contains('/') && runs > 0).then_some((name, runs))
}

#[cfg(test)]
mod repeat_request_tests {
    use super::repeat_request;

    #[test]
    fn names_its_own_suites_case_only() {
        let spec = Some("utilities:process-utils/timeout-forward:200");
        assert_eq!(repeat_request(spec, "utilities"), Some(("process-utils/timeout-forward", 200)));
        assert_eq!(repeat_request(spec, "signals"), None);
        assert_eq!(repeat_request(None, "utilities"), None);
        for bad in ["utilities:process-utils/timeout-forward:0", "utilities:process-utils:5",
                    "utilities:process-utils/timeout-forward", "utilities:a/b:5:6", "utilities:a/b:x"] {
            assert_eq!(repeat_request(Some(bad), "utilities"), None, "{bad}");
        }
    }
}

// The final panel's bounded reason slots are initialized before the baseline,
// like its state table and display. Unused slots stay owned until the panel ends.
fn panel_reason_storage(states: &[Vec<State>], textual: bool) -> Vec<Vec<String>> {
    if !textual { return Vec::new(); }
    states.iter().map(|cases| cases.iter().map(|_| String::with_capacity(MSG_MAX)).collect()).collect()
}

fn retain_panel_reason(state: &mut State, slot: &mut String) {
    if let State::Done(Outcome::Fail { msg, .. } | Outcome::Skip { msg }) = state {
        let mut reason = std::mem::take(slot);
        reason.push_str(msg);
        *msg = reason;
    }
}

fn monotonic_ns() -> Option<i128> { time::now_monotonic().ok().map(|ts| ts.as_nanos()) }

fn ms_since(start: Option<i128>) -> u64 {
    match (start, monotonic_ns()) {
        (Some(start), Some(now)) if now >= start => ((now - start) / 1_000_000) as u64,
        _ => 0,
    }
}

fn screen_ms_since(start: Option<i128>) -> u64 {
    match (start, monotonic_ns()) {
        (Some(start), Some(now)) if now >= start => screen::elapsed_ns(start as u64, now as u64) / 1_000_000,
        _ => 0,
    }
}

/// Run a case in this process (the case's forked child).
fn run_inline(case: &Case) -> Outcome {
    screen::enter_case();
    let start = monotonic_ns();
    let result = (case.run)();
    let ms = screen_ms_since(start);
    let result = result.and(publish_judged()).and(publish_input()).and(publish_values());
    match result {
        Ok(()) => Outcome::Pass { ms },
        Err(CaseError::Fail(msg)) => Outcome::Fail { ms, msg: plain(&msg) },
        Err(CaseError::Skip(msg)) => Outcome::Skip { msg: plain(&msg) },
    }
}

/// Capture CPU custody immediately when the pinned workers cannot rendezvous.
/// The parent reports it at the failed case boundary.
pub fn pin_progress_missed() {
    cpu_progress(2);
}

fn cpu_progress(action: u64) {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        use libbreenix::syscall::{nr, raw};
        // This suite-only prctl accepts a scalar action and no user pointer.
        let _ = raw::syscall2(nr::PRCTL, 0x4252_0009, action);
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = action;
}

fn heap_case(action: u64) -> u64 {
    use libbreenix::syscall::{nr, raw};
    let result = unsafe { raw::syscall2(nr::PRCTL, 0x4252_000a, action) };
    if result as i64 > 0 { result } else { 0 }
}

/// The child's report on the result pipe: `P <ms>`, `F <ms> <msg>` or `S <msg>`.
fn report(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Pass { ms } => std::format!("P {ms}"),
        Outcome::Fail { ms, msg } => std::format!("F {ms} {msg}"),
        Outcome::Skip { msg } => std::format!("S {msg}"),
    }
}

fn parse_report(text: &str) -> Option<Outcome> {
    let (kind, rest) = text.split_once(' ')?;
    match kind {
        "P" => Some(Outcome::Pass { ms: rest.trim().parse().ok()? }),
        "F" => {
            let (ms, msg) = rest.split_once(' ').unwrap_or((rest, ""));
            Some(Outcome::Fail { ms: ms.parse().ok()?, msg: plain(msg) })
        }
        "S" => Some(Outcome::Skip { msg: plain(rest) }),
        _ => None,
    }
}

/// Read the child's report once it has exited. Poll first: a grandchild may still
/// hold the write end, so a bare read could block.
fn read_report(reader: Fd) -> Option<Outcome> {
    let mut fds = [PollFd::new(reader, poll_events::POLLIN)];
    if io::poll(&mut fds, 0).ok()? == 0 || fds[0].revents & poll_events::POLLIN == 0 {
        return None;
    }
    let mut buf = [0u8; 256];
    let n = io::read(reader, &mut buf).ok().filter(|&n| n > 0)?;
    parse_report(std::str::from_utf8(&buf[..n]).ok()?)
}

/// Timed-out waits in a row that may see the monotonic clock stand still before the
/// suite decides it has stopped. Each lasts at least a millisecond of a working clock,
/// so a clock that moves does not reach this many.
const CLOCK_STALL_WAKES: u32 = 1_000;

/// How a wait for a child ended.
enum Waited {
    /// It exited, with this wait status.
    Exited(i32),
    /// It was still running when the limit passed, after this many ms.
    TimedOut(u64),
    /// The monotonic clock stopped moving, this many ms in.
    ClockStopped(u64),
    /// waitpid failed.
    Failed(Error),
    /// It reported and published its judged frame for the stage's pictures: this message.
    Published([u8; 24]),
}

/// How often the live strip is redrawn while the runner waits for a case.
const FRAME_MS: i128 = 66;

/// Wait up to `limit_ms` after `start` for `pid` to exit, calling `frame` at intervals of
/// about `FRAME_MS` meanwhile. The runner sleeps in `poll` between checks rather than spinning:
/// on `report`, the case's report pipe, which is readable once the case has reported and
/// hung up once it has exited; on `window`, `published` and `stage`, whose requests to
/// draw the stage it serves; and otherwise until the next frame or the limit, or for 1 ms
/// once the case has reported.
/// A wait that timed out with the monotonic clock standing still counts towards
/// `CLOCK_STALL_WAKES`, which ends the wait as a stopped clock. (A poll's timeout runs on
/// that clock, so a stopped clock wakes the runner only through the pipes.)
fn wait_exit(pid: i32, mut start: Option<i128>, limit_ms: u64, frame: &mut dyn FnMut(), window: Option<Fd>, published: Option<Fd>, mut report: Option<Fd>, mut stage: Option<(Fd, Fd)>, mut results: Option<&mut ResultPipe<'_>>) -> Waited {
    let case_clock = report.is_some();
    let mut awaiting_window = window.is_some();
    let mut excluded_before = 0;
    let mut last = monotonic_ns();
    let mut still = 0;
    let mut drawn = last;
    let mut timed_out = false;
    loop {
        if let Some(results) = results.as_mut() { results.drain(); }
        if awaiting_window {
            let mut bytes = [0u8; 8];
            if let Some(fd) = window {
                if io::read(fd, &mut bytes).ok() == Some(8) {
                    start = Some(u64::from_le_bytes(bytes) as i128);
                    excluded_before = screen::window_excluded();
                    awaiting_window = false;
                }
            }
        }
        if let Some(fd) = published {
            let mut message = [0u8; 24];
            if io::read(fd, &mut message).ok() == Some(24) {
                return Waited::Published(message);
            }
        }
        let mut status = 0;
        match process::waitpid(pid, &mut status, WNOHANG) {
            Ok(done) if done.raw() as i32 == pid => return Waited::Exited(status),
            Err(error) => return Waited::Failed(error),
            _ => {}
        }
        let now = monotonic_ns();
        let ms = if !case_clock { ms_since(start) } else { match (start, now) {
            (Some(start), Some(now)) => (now.saturating_sub(start) as u64)
                .saturating_sub(screen::excluded_ns(now as u64).saturating_sub(excluded_before)) / 1_000_000,
            _ => 0,
        }};
        // Observation has its own wall-clock supervision even while case time pauses.
        if case_clock && now.is_some_and(|now| screen::overdue(now as u64)) {
            return Waited::TimedOut(ms);
        }
        // Setup cannot outlive the existing 120-second progress watchdog. The
        // named case gets exactly limit_ms after its one-shot warm-up signal.
        let active_limit = if awaiting_window { 120_000 } else { limit_ms };
        if ms >= active_limit || (awaiting_window && ms_since(start) >= 120_000) {
            return Waited::TimedOut(ms);
        }
        if now.is_none() || (timed_out && now == last) {
            still += 1;
            if still >= CLOCK_STALL_WAKES {
                return Waited::ClockStopped(ms);
            }
        } else {
            still = 0;
            last = now;
        }
        let mut next_frame = FRAME_MS;
        if let (Some(now), Some(then)) = (now, drawn) {
            if now - then >= FRAME_MS * 1_000_000 {
                frame();
                drawn = Some(now);
            } else {
                next_frame = FRAME_MS - (now - then) / 1_000_000;
            }
        }
        let mut fds = [PollFd::new(Fd::from_raw(0), poll_events::POLLIN); 5];
        let mut n = 0;
        for fd in [report, published, window.filter(|_| awaiting_window), stage.map(|(r, _)| r), results.as_ref().and_then(|r| r.poll_fd())].into_iter().flatten() {
            fds[n] = PollFd::new(fd, poll_events::POLLIN);
            n += 1;
        }
        let timeout = if report.is_some() {
            (next_frame as u64).min(active_limit - ms).max(1)
        } else {
            1
        };
        let ready = io::poll(&mut fds[..n], timeout as i32).unwrap_or(0);
        timed_out = ready == 0;
        let woke = |fd: Fd| fds[..n].iter().any(|p| p.fd == fd.raw() as i32 && p.revents != 0);
        // Once the case has reported or exited, its report pipe stays readable: from then
        // on the exit is a waitpid away.
        if report.is_some_and(woke) {
            report = None;
        }
        // The case's live checks ask the runner to draw the stage; a closed pipe ends that.
        if let Some((requests, answers)) = stage.filter(|(r, _)| woke(*r)) {
            let served = read_message(requests).is_some_and(|m| write_message(answers, &crate::suite_stage::serve(&m)));
            if !served {
                stage = None;
            }
        }
    }
}

/// Kill a child that has run too long and reap it. Returns a note for the FAIL
/// message when it could not be reaped.
fn stop_child(pid: i32) -> &'static str {
    if signal::kill(pid, SIGKILL).is_err() {
        return "; SIGKILL failed, the case may still be running";
    }
    match wait_exit(pid, monotonic_ns(), 1000, &mut || {}, None, None, None, None, None) {
        Waited::Exited(_) => "",
        Waited::Failed(_) => "; waitpid failed after SIGKILL",
        Waited::TimedOut(_) | Waited::ClockStopped(_) | Waited::Published(_) => "; still running after SIGKILL",
    }
}

// The GUI role boundary: production PID 1 and non-GUI runners keep their paths.
fn scoped_gui(gui: bool) -> bool {
    gui && process::getpid().is_ok_and(|pid| pid.raw() != 1)
}

fn start_scoped_runner() -> Result<(), String> {
    if let Some(value) = std::env::var_os("BREENIX_SUITE_TRANSCRIPT_FD") {
        let number = value.to_str().and_then(|s| s.parse::<i32>().ok()).filter(|&fd| fd >= 0)
            .ok_or("invalid suite transcript descriptor")?;
        let fd = Fd::from_raw(number as u64);
        let flags = io::fcntl(fd, io::fcntl_cmd::F_GETFD, 0).map_err(|e| e.to_string())?;
        io::fcntl(fd, io::fcntl_cmd::F_SETFD, if number > 2 { flags | i64::from(io::fd_flags::FD_CLOEXEC) } else { flags & !i64::from(io::fd_flags::FD_CLOEXEC) })
            .map_err(|e| e.to_string())?;
        TRANSCRIPT_FD.store(number, Ordering::Relaxed);
    }
    process::set_child_subreaper(true).map_err(|e| std::format!("runner subreaper: {e}"))
}

fn transcript_output() -> Fd {
    Fd::from_raw(TRANSCRIPT_FD.load(Ordering::Relaxed) as u64)
}

// A case keeps its VALUE/WAIT copy and closes the private transcript.
fn detach_transcript() {
    let fd = TRANSCRIPT_FD.swap(1, Ordering::Relaxed);
    if fd > 2 { let _ = io::close(Fd::from_raw(fd as u64)); }
}

fn sweep_for_role(gui: bool) -> Option<&'static str> {
    if scoped_gui(gui) { descendants::sweep_descendants() } else { sweep() }
}

/// How long the runner waits for the processes a case left behind to die once killed.
const SWEEP_MS: u64 = 2000;
/// How often the sweep repeats its kill(-1), for a process forked after the last one.
const SWEEP_REKILL_MS: u64 = 250;

/// Kill and reap every process the case left behind. Running as PID 1, the runner
/// is by now the parent of each of them, or of an ancestor that is; as any other
/// PID, the case's orphans went to init and are left alone. Returns a note for the
/// case's result when some outlived SIGKILL.
fn sweep() -> Option<&'static str> {
    let mut status = 0;
    if !process::getpid().is_ok_and(|pid| pid.raw() == 1)
        || process::waitpid(-1, &mut status, WNOHANG).is_err()
    {
        return None;
    }
    let start = monotonic_ns();
    let mut killed: Option<u64> = None;
    loop {
        let ms = ms_since(start);
        if killed.map_or(true, |at| ms >= at + SWEEP_REKILL_MS) {
            let _ = signal::kill(-1, SIGKILL);
            killed = Some(ms);
        }
        if process::waitpid(-1, &mut status, WNOHANG).is_err() {
            return None;
        }
        if ms >= SWEEP_MS {
            return Some("processes it started outlived SIGKILL");
        }
        let _ = process::yield_now();
    }
}

/// How far CLOCK_REALTIME may move against CLOCK_MONOTONIC across a case before the
/// runner sets it back.
pub const REALTIME_SLACK_MS: i128 = 100;

/// CLOCK_REALTIME less CLOCK_MONOTONIC, in nanoseconds.
fn realtime_offset() -> Option<i128> {
    let real = time::now_realtime().ok()?.as_nanos();
    Some(real - monotonic_ns()?)
}

/// After a case: when CLOCK_REALTIME has moved more than REALTIME_SLACK_MS against
/// CLOCK_MONOTONIC since `before`, set it back and say so, and whether that took.
fn restore_realtime(before: Option<i128>) -> Option<String> {
    let before = before?;
    let moved = realtime_offset()? - before;
    if moved.abs() <= REALTIME_SLACK_MS * 1_000_000 {
        return None;
    }
    let target = monotonic_ns()? + before;
    let set = time::clock_settime(clock::REALTIME, &Timespec {
        tv_sec: target.div_euclid(1_000_000_000) as i64,
        tv_nsec: target.rem_euclid(1_000_000_000) as i64,
    });
    let after = realtime_offset().map(|offset| offset - before);
    let put_back = match (set, after) {
        (Ok(()), Some(after)) if after.abs() <= REALTIME_SLACK_MS * 1_000_000 => "the runner set it back",
        _ => "the runner could not set it back",
    };
    Some(std::format!("it left CLOCK_REALTIME {} ms off; {put_back}", moved / 1_000_000))
}

/// `outcome`, failed with `note` added.
fn with_note(outcome: Outcome, note: &str) -> Outcome {
    match outcome {
        Outcome::Pass { ms } => Outcome::Fail { ms, msg: plain(&std::format!("the case passed, but {note}")) },
        Outcome::Fail { ms, msg } => Outcome::Fail { ms, msg: plain(&std::format!("{msg}; {note}")) },
        Outcome::Skip { msg } => Outcome::Fail { ms: 0, msg: plain(&std::format!("skipped ({msg}), but {note}")) },
    }
}

/// In the child: send stdout and stderr to /dev/null, so nothing the case prints
/// reaches the suite's serial lines.
fn silence_output() -> Result<(), Error> {
    let null = fs::open("/dev/null", fs::O_WRONLY)?;
    io::dup2(null, Fd::STDOUT)?;
    io::dup2(null, Fd::STDERR)?;
    if null != Fd::STDOUT && null != Fd::STDERR {
        let _ = io::close(null);
    }
    Ok(())
}

/// In the child: keep a close-on-exec copy of stdout for the case's VALUE and WAIT
/// records, named for the suite and the case.
fn keep_record_output(suite: &str, name: &str) {
    if let Ok(fd) = io::fcntl(transcript_output(), io::fcntl_cmd::F_DUPFD_CLOEXEC, 3) {
        RECORD_FD.store(fd as i32, Ordering::Relaxed);
        let _ = RECORD_NAMES.set((std::format!("SUITE {suite} "), String::from(name)));
    }
}

/// The reader alone is nonblocking. Its writer remains a blocking PIPE_BUF writer.
struct ResultPipe<'a> {
    reader: Fd,
    writer: Option<Fd>,
    accounting: result::Accounting<'a>,
    eof: bool,
}

impl<'a> ResultPipe<'a> {
    fn new(suite: &'a str, name: &'a str, checks: &'a [&'a str], collects: bool) -> Result<Self, String> {
        let accounting = result::Accounting::new(suite, name, checks, collects)?;
        let (reader, writer) = io::pipe2(status_flags::O_CLOEXEC).map_err(|e| std::format!("result pipe: {e}"))?;
        if let Err(error) = io::fcntl_setfl(reader, status_flags::O_NONBLOCK) {
            let _ = (io::close(reader), io::close(writer));
            return Err(std::format!("result pipe reader: {error}"));
        }
        Ok(Self { reader, writer: Some(writer), accounting, eof: false })
    }

    fn in_child(&self) {
        let _ = io::close(self.reader);
        RESULT_FD.store(self.writer.unwrap().raw() as i32, Ordering::Relaxed);
    }

    fn in_parent(&mut self) {
        if let Some(writer) = self.writer.take() { let _ = io::close(writer); }
    }

    fn poll_fd(&self) -> Option<Fd> { (!self.eof).then_some(self.reader) }

    fn drain(&mut self) {
        // Yield to waitpid and the deadline even if a misbehaving child keeps writing.
        self.drain_reads(16);
    }

    fn drain_reads(&mut self, reads: usize) {
        let mut bytes = [0u8; result::MAX_RECORD_BYTES];
        for _ in 0..reads {
            if self.eof { break; }
            match io::read(self.reader, &mut bytes) {
                Ok(0) => { self.eof = true; self.accounting.eof(); }
                Ok(n) => self.accounting.feed(&bytes[..n], emit),
                Err(Error::Os(crate::errno::Errno::EINTR)) => continue,
                Err(Error::Os(crate::errno::Errno::EAGAIN)) => break,
                Err(error) => { self.accounting.refuse(&std::format!("result pipe read: {error}")); break; }
            }
        }
    }

    fn finish(&mut self, outcome: Outcome) -> Outcome {
        // Reaping can precede the kernel's out-of-lock descriptor closes. Drain
        // to EOF, waiting for that close within the existing teardown bound.
        // A retained writer still fails closed when the bound expires.
        let deadline = monotonic_ns().map(|now| now + i128::from(SWEEP_MS) * 1_000_000);
        loop {
            self.drain_reads(result::RECORDS_PER_CASE + 1);
            if self.eof { break; }
            let Some(left) = deadline.zip(monotonic_ns()).map(|(end, now)| end - now) else { break };
            if left <= 0 { break; }
            let timeout = ((left + 999_999) / 1_000_000).min(100) as i32;
            let mut fd = [io::PollFd::new(self.reader, io::poll_events::POLLIN)];
            if io::poll(&mut fd, timeout).is_err() { break; }
        }
        if !self.eof { self.accounting.refuse("result pipe did not reach EOF after case teardown"); }
        match self.accounting.problem() {
            Some(note) => match outcome {
                Outcome::Pass { ms } => Outcome::Fail { ms, msg: plain(&note) },
                other => with_note(other, &note),
            },
            None => outcome,
        }
    }
}

impl Drop for ResultPipe<'_> {
    fn drop(&mut self) {
        let _ = io::close(self.reader);
        if let Some(writer) = self.writer { let _ = io::close(writer); }
    }
}

/// Run a case in a forked child, giving it `limit_ms`, and keep the live strip up to
/// date while it runs.
#[path = "suite_run_case.rs"]
mod case_run;
use case_run::run_case;

fn run_case_body(case: &Case, limit_ms: u64, suite: &str, name: &str, gui: bool, screen: &mut Screen, feed: &mut Feed) -> Outcome {
    let mut session = if gui {
        match case.supervisor.map(|serve| {
            if case.collects { session_runner::RunnerSession::start_collecting(serve, suite, name) }
            else { session_runner::RunnerSession::start(serve) }
        }).transpose() {
            Ok(session) => session,
            Err(msg) => return Outcome::Fail { ms: 0, msg },
        }
    } else { None };
    let logic_limit_ms = if session.is_some() && case.collects { limit_ms.saturating_sub(1500) } else { limit_ms };
    screen.judged = None;screen.timing=None;
    let mut results = if gui {
        match ResultPipe::new(suite, name, case.checks, case.collects) {
            Ok(pipe) => Some(pipe),
            Err(msg) => return Outcome::Fail { ms: 0, msg: plain(&msg) },
        }
    } else { None };
    // The live strip's copy of the case's records, when the strip is on.
    let live = if screen.live_on() || screen.gui {
        io::pipe2(status_flags::O_CLOEXEC | status_flags::O_NONBLOCK).ok()
    } else {
        None
    };
    let realtime = realtime_offset();
    // Close-on-exec so a case that execs never leaves the report pipe open.
    let (reader, writer) = match io::pipe2(status_flags::O_CLOEXEC) {
        Ok(ends) => ends,
        Err(error) => {
            if let Some((r, w)) = live { let _ = (io::close(r), io::close(w)); }
            return Outcome::Fail { ms: 0, msg: plain(&std::format!("could not start the case: pipe failed: {error}")) };
        }
    };
    JUDGED_RUNNER.store(process::getpid().map_or(0, |pid| pid.raw()) as u64, Ordering::Relaxed);
    JUDGED_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    // A prior interrupted boot may have left this PID/sequence on a reused disk.
    JUDGED_ENABLED.store(screen.gui, Ordering::Relaxed);
    READBACK_ENABLED.store(suite == "gpu", Ordering::Relaxed);
    let _screen_clock = screen::begin(suite);
    // G1-G6 retain the runner owner they were checked against. G7's console
    // cases explicitly start above the kernel console, with no runner owner.
    if screen.gpu.is_some() && name.starts_with("present/") { let _ = graphics::give_back_display(); }
    for path in [judged_path(), std::format!("{}.new", judged_path()), std::format!("{}.time",judged_path()), std::format!("{}.input",judged_path()), std::format!("{}.values",judged_path())].into_iter().filter(|_| judged_transport_enabled(screen.gui, suite)) {
        if let Err(e) = std::fs::remove_file(path) {
            if e.kind() != std::io::ErrorKind::NotFound {
                let _ = (io::close(reader),io::close(writer));
                if let Some((r,w)) = live { let _ = (io::close(r),io::close(w)); }
                return Outcome::Fail{ms:0,msg:std::format!("cannot clear judged transport: {e}")};
            }
        }
    }
    if screen.gui {
        screen.stage_result(crate::suite_stage::begin());
        screen.stage_result(crate::suite_stage::release_for(name));
    }
    let window = if WARMED_WINDOWS.contains(&(suite, name)) {
        match io::pipe2(status_flags::O_CLOEXEC | status_flags::O_NONBLOCK) {
            Ok(ends) => Some(ends),
            Err(error) => {
                let _ = (io::close(reader), io::close(writer));
                if let Some((r, w)) = live { let _ = (io::close(r), io::close(w)); }
                return Outcome::Fail { ms: 0, msg: plain(&std::format!("timed-window pipe failed: {error}")) };
            }
        }
    } else { None };
    // A GUI suite's case tells the runner what it published for the stage's pictures, and
    // waits for the runner to sample it (ruling B36); its live checks ask the runner to draw
    // the stage on the other two pipes.
    let pictures = if screen.gui {
        match (io::pipe2(status_flags::O_CLOEXEC | status_flags::O_NONBLOCK), io::pipe2(status_flags::O_CLOEXEC),
               io::pipe2(status_flags::O_CLOEXEC), io::pipe2(status_flags::O_CLOEXEC)) {
            (Ok(tell), Ok(answer), Ok(request), Ok(drawn)) => Some((tell, answer, request, drawn)),
            (tell, answer, request, drawn) => {
                for (r, w) in [tell, answer, request, drawn].into_iter().flatten() { let _ = (io::close(r), io::close(w)); }
                let _ = (io::close(reader), io::close(writer));
                if let Some((r, w)) = live { let _ = (io::close(r), io::close(w)); }
                if let Some((r, w)) = window { let _ = (io::close(r), io::close(w)); }
                return Outcome::Fail { ms: 0, msg: String::from("could not start the case: the picture pipes failed") };
            }
        }
    } else { None };
    sequence::case_started(limit_ms.saturating_add(SWEEP_MS));
    let start = monotonic_ns();
    HOSTKEY_SEQ.fetch_add(RECORDS_PER_CASE as u64, Ordering::Relaxed);
    match process::fork() {
        Ok(ForkResult::Child) => {
            if let Some(session) = session.as_mut() { session.in_child(); }
            sequence::in_child();
            if let Some(results) = &results { results.in_child(); }
            let _ = io::close(reader);
            if let Some((r, w)) = window {
                let _ = io::close(r);
                CASE_WINDOW_FD.store(w.raw() as i32, Ordering::Relaxed);
            }
            if let Some((live_reader, live_writer)) = live {
                let _ = io::close(live_reader);
                LIVE_FD.store(live_writer.raw() as i32, Ordering::Relaxed);
            }
            if let Some(((tell_r, tell_w), (answer_r, answer_w), (request_r, request_w), (drawn_r, drawn_w))) = pictures {
                let _ = (io::close(tell_r), io::close(answer_w), io::close(request_r), io::close(drawn_w));
                PUBLISHED_FD.store(tell_w.raw() as i32, Ordering::Relaxed);
                SAMPLED_FD.store(answer_r.raw() as i32, Ordering::Relaxed);
                STAGE_REQUEST_FD.store(request_w.raw() as i32, Ordering::Relaxed);
                STAGE_ANSWER_FD.store(drawn_r.raw() as i32, Ordering::Relaxed);
            }
            let initial_limit = if window.is_some() { 120_000 } else { logic_limit_ms };
            let deadline = start.map_or(0, |start| (start + initial_limit as i128 * 1_000_000) as u64);
            CASE_DEADLINE_NS.store(deadline, Ordering::Relaxed);
            let _ = CASE_NAME.set(String::from(name));
            keep_record_output(suite, name);
            detach_transcript();
            let ready = if screen.gui && crate::suite_stage::case_takes_display(name) { crate::suite_stage::take_display() } else { Ok(()) };
            let outcome = match ready.and_then(|()| silence_output().map_err(|e| e.to_string())) {
                Ok(()) => run_inline(case),
                Err(error) => Outcome::Fail {
                    ms: 0,
                    msg: plain(&std::format!("could not send the case's output to /dev/null: {error}")),
                },
            };
            let line = report(&outcome);
            let _ = io::write(writer, line.as_bytes());
            screen::finish();
            hand_over_picture();
            process::exit(0)
        }
        Ok(ForkResult::Parent(pid)) => {
            let pid = pid.raw() as i32;
            if let Some(session) = session.as_mut() { session.in_parent(); }
            if let Some(results) = results.as_mut() { results.in_parent(); }
            let _ = io::close(writer);
            if let Some((_, w)) = window { let _ = io::close(w); }
            let live_reader = live.map(|(live_reader, live_writer)| {
                let _ = io::close(live_writer);
                live_reader
            });
            let (tell, answer, stage) = match pictures {
                Some(((tell_r, tell_w), (answer_r, answer_w), (request_r, request_w), (drawn_r, drawn_w))) => {
                    let _ = (io::close(tell_w), io::close(answer_r), io::close(request_w), io::close(drawn_r));
                    (Some(tell_r), Some(answer_w), Some((request_r, drawn_w)))
                }
                None => (None, None, None),
            };
            let mut waited = {
                let mut frame = || {
                    if let Some(fd) = live_reader { feed.drain(fd); }
                    screen.frame(feed);
                };
                wait_exit(pid, start, logic_limit_ms, &mut frame, window.map(|(r, _)| r), tell, Some(reader), stage, results.as_mut())
            };
            if let Waited::Published(message) = waited {
                // The case has reported: its measured window ends before the stage composes.
                let ms = ms_since(start);
                screen.stage_result(crate::suite_stage::end());
                if let Some(p) = published(&message) {
                    screen.stage_result(crate::suite_stage::sample(p));
                }
                if let Some(fd) = answer { let _ = io::write(fd, &[1]); }
                waited = match wait_exit(pid, monotonic_ns(), if session.is_some() && case.collects { logic_limit_ms.saturating_sub(ms_since(start)) } else { 5_000 }, &mut || {}, None, None, None, None, results.as_mut()) {
                    Waited::TimedOut(_) => Waited::TimedOut(ms),
                    other => other,
                };
            }
            for fd in [tell, answer].into_iter().chain(stage.into_iter().flat_map(|(r, w)| [Some(r), Some(w)])).flatten() { let _ = io::close(fd); }
            let trigger = match &waited {
                Waited::TimedOut(_) => collection::Trigger::Timeout,
                Waited::Exited(status) if process::wifsignaled(*status)
                    || (process::wifexited(*status) && process::wexitstatus(*status) != 0) => collection::Trigger::Crash,
                _ => collection::Trigger::Fail,
            };
            let outcome = match waited {
                Waited::Exited(status) => exited(status, reader, ms_since(start)),
                Waited::Published(_) => Outcome::Fail { ms: ms_since(start), msg: String::from("the case published two pictures") },
                Waited::TimedOut(ms) => {
                    cpu_progress(1);
                    let note = stop_child(pid);
                    Outcome::Fail { ms, msg: plain(&std::format!("timed out after {logic_limit_ms} ms{note}")) }
                }
                Waited::ClockStopped(ms) => {
                    cpu_progress(1);
                    let note = stop_child(pid);
                    Outcome::Fail {
                        ms,
                        msg: plain(&std::format!("the monotonic clock stopped {ms} ms into the case; it was killed{note}")),
                    }
                }
                Waited::Failed(error) => {
                    let note = stop_child(pid);
                    Outcome::Fail { ms: ms_since(start), msg: plain(&std::format!("waitpid failed: {error}{note}")) }
                }
            };
            if matches!(outcome, Outcome::Fail { .. }) {
                cpu_progress(0);
            }
            let outcome = if let Some(session) = session.as_mut() {
                if case.collects {
                    // Drain the dead case before choosing collect/discard: a final
                    // mismatch or missing declared check converts Ok into FAIL.
                    let outcome = if let Some(results) = results.as_mut() {
                        results.drain();
                        match results.accounting.problem() {
                            Some(note) => with_note(outcome, &note),
                            None => outcome,
                        }
                    } else { outcome };
                    let request = if matches!(outcome, Outcome::Fail { .. }) {
                        collection::Request::Collect(trigger)
                    } else if std::fs::read_to_string("/etc/breenix/uitest-save").is_ok_and(|s| s.trim() == "all") {
                        collection::Request::Collect(collection::Trigger::SaveAll)
                    } else { collection::Request::Discard };
                    let deadline = monotonic_ns().map(|t| t + i128::from(control::HANG_MS) * 1_000_000);
                    let collected = session.collect_until(deadline, request, suite, name, |line| {
                        if let Some(results) = results.as_mut() { results.accounting.accept(line)?; }
                        emit(line);
                        Ok(())
                    });
                    match collected {
                        Ok(()) => {
                            if matches!(request, collection::Request::Collect(_)) {
                                emit(&std::format!("SUITE {suite} VALUE {name} collection-done=1bool\n"));
                                emit(&std::format!("SUITE {suite} VALUE {name} collection-ms={}ms\n", ms_since(start)));
                            }
                            outcome
                        },
                        Err(note) => {
                            let reason = if note == "session supervisor died" { "supervisor-died" } else { "collector-timeout" };
                            let trigger = match request { collection::Request::Collect(t) => t, collection::Request::Discard => trigger };
                            emit(&std::format!("SUITE {suite} COLLECT {name} trigger={} screen=none:{reason} windows=0 remnants=0 artifacts=none:{reason}\n", trigger.name()));
                            match outcome {
                                Outcome::Pass { ms } => Outcome::Fail { ms, msg: note },
                                other => other,
                            }
                        }
                    }
                } else {
                    match session.finish(control::HANG_MS) {
                        Ok(()) => outcome,
                        Err(note) => {
                            let reason = if note == "session supervisor died" { "supervisor-died" } else { "collector-timeout" };
                            emit(&std::format!("SUITE {suite} COLLECT {name} trigger=fail screen=none:{reason} windows=0 remnants=0 artifacts=none:{reason}\n"));
                            match outcome {
                                Outcome::Pass { ms } => Outcome::Fail { ms, msg: note },
                                other => other,
                            }
                        }
                    }
                }
            } else { outcome };
            if screen.gui {
                screen.stage_result(crate::suite_stage::end());
                screen.stage_result(crate::suite_stage::restore_after(name));
            }
            let _ = io::close(reader);
            if let Some((r, _)) = window { let _ = io::close(r); }
            if let Some(fd) = live_reader {
                feed.drain(fd);
                let _ = io::close(fd);
            }
            if let Some(session) = session.as_mut() { session.handoff_to_sweep(); }
            let outcome = match sweep_for_role(gui) {
                Some(note) => with_note(outcome, note),
                None => outcome,
            };
            let outcome = if let Some(results) = results.as_mut() { results.finish(outcome) } else { outcome };
            let outcome = match collect_judged() {
                Ok(frame) => { screen.judged = frame.map(std::sync::Arc::new); outcome }
                Err(note) => with_note(outcome, &note),
            };
            let outcome=match collect_timing(){Ok(timing)=>{screen.timing=timing;outcome},Err(note)=>with_note(outcome,&note)};
            match restore_realtime(realtime) {
                Some(note) => with_note(outcome, &note),
                None => outcome,
            }
        }
        Err(error) => {
            let _ = io::close(reader);
            let _ = io::close(writer);
            if let Some((r, w)) = window { let _ = (io::close(r), io::close(w)); }
            if let Some((r, w)) = live { let _ = (io::close(r), io::close(w)); }
            if let Some((a, b, c, d)) = pictures {
                for (r, w) in [a, b, c, d] { let _ = (io::close(r), io::close(w)); }
            }
            Outcome::Fail { ms: 0, msg: plain(&std::format!("could not start the case: fork failed: {error}")) }
        }
    }
}

/// The outcome of a child that has exited: its report, or what happened to it.
fn exited(status: i32, reader: Fd, ms: u64) -> Outcome {
    let reported = read_report(reader);
    if process::wifexited(status) && process::wexitstatus(status) == 0 {
        if let Some(outcome) = reported { return outcome; }
        return Outcome::Fail { ms, msg: String::from("the case exited without a result") };
    }
    let msg = if process::wifsignaled(status) {
        std::format!("the case crashed: killed by signal {}", process::wtermsig(status))
    } else if process::wifexited(status) {
        exit_status_message(process::wexitstatus(status))
    } else {
        String::from("the case ended abnormally")
    };
    Outcome::Fail { ms, msg }
}

/// What a case that exited with `code` before reporting is failed with.
fn exit_status_message(code: i32) -> String {
    if code == RECORD_WRITE_FAILED_STATUS {
        return std::format!("the case could not write a record and stopped (SUITE_RECORD_WRITE_FAILED, status {code})");
    }
    std::format!("the case exited with status {code} before reporting")
}

/// Reap any children forever; the final panel stays on screen, its clocks ticking.
fn idle(screen: &mut Screen, feed: &Feed) -> ! {
    loop {
        let mut status = 0;
        while process::waitpid(-1, &mut status, WNOHANG).is_ok_and(|pid| pid.raw() != 0) {}
        screen.frame(feed);
        let _ = time::sleep_ms(250);
    }
}

/// A VALUE record as the live strip holds it.
#[derive(Clone)]
pub(super) struct Value {
    pub(super) name: String,
    pub(super) number: i64,
    pub(super) unit: String,
    pub(super) expect: Option<(i64, i64)>,
}

/// The most values the live strip keeps for one case.
const FEED_VALUES: usize = 32;

/// What the live strip shows: the running case, fed by its VALUE and WAIT records.
/// The last case's ended wait and its values stay up until the next case reports.
#[derive(Default)]
struct Feed {
    case: String,
    started: Option<i128>,
    /// The case `wait` and `values` came from.
    from: String,
    wait: Option<diagnostics::Wait>,
    /// The VALUE that ends `wait`.
    wait_result: String,
    values: Vec<Value>,
    /// The case's PULSES: the programmed period, the lateness allowed and the expiry
    /// times, in microseconds.
    pulses: Option<(i64, i64, Vec<i64>)>,
    /// Shown when no case runs.
    idle: String,
    /// The start of a record not yet ended by its newline.
    partial: Vec<u8>,
}

/// `text` as a whole number and its unit: `-12us` is (-12, "us"). A fraction, which
/// this runner's cases never print, is not taken.
fn number_unit(text: &str) -> Option<(i64, &str)> {
    let digits = text.char_indices().find(|&(i, c)| !(c.is_ascii_digit() || (i == 0 && c == '-')))
        .map_or(text.len(), |(i, _)| i);
    let unit = &text[digits..];
    if !unit.bytes().all(|b| b.is_ascii_lowercase()) { return None; }
    Some((text[..digits].parse().ok()?, unit))
}

impl Feed {
    fn start(&mut self, case: &str) {
        self.carry(String::from(case), String::new());
        self.started = monotonic_ns();
    }

    fn finish(&mut self, idle: String) {
        self.carry(String::new(), idle);
        self.started = None;
    }

    /// Move on to `case`, keeping what the last one measured, its wait only if it ended.
    fn carry(&mut self, case: String, idle: String) {
        if self.wait.is_some_and(|wait| wait.result.is_none()) {
            self.wait = None;
        }
        self.case = case;
        self.idle = idle;
        self.partial.clear();
    }

    /// The running case reports: drop what the last one left on screen.
    fn own(&mut self) {
        if self.from != self.case {
            self.from = self.case.clone();
            self.wait = None;
            self.values.clear();
            self.pulses = None;
        }
    }

    /// Read what the case has sent so far, without blocking.
    fn drain(&mut self, fd: Fd) {
        let mut buf = [0u8; 512];
        while let Ok(n) = io::read(fd, &mut buf) {
            if n == 0 { break; }
            self.partial.extend_from_slice(&buf[..n]);
        }
        while let Some(end) = self.partial.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.partial.drain(..=end).collect();
            if let Ok(line) = std::str::from_utf8(&line) { self.take(line.trim()); }
        }
    }

    /// Take one record: `SUITE <id> VALUE <name> <n>=<number><unit> [expect=<low>..<high><unit>]`,
    /// `SUITE <id> WAIT <name> until=<ms> for=<ms> result=<n>` or
    /// `SUITE <id> PULSES <name> every=<us> limit=<us> at=<us>,...`.
    fn take(&mut self, line: &str) {
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.as_slice() {
            ["SUITE", _, "VALUE", _, measure, rest @ ..] => {
                let Some((name, quantity)) = measure.split_once('=') else { return };
                let Some((number, unit)) = number_unit(quantity) else { return };
                self.own();
                let expect = rest.first().and_then(|e| e.strip_prefix("expect="))
                    .and_then(|range| range.split_once(".."))
                    .and_then(|(low, high)| Some((low.parse().ok()?, number_unit(high)?.0)));
                if self.values.len() == FEED_VALUES { return; }
                self.values.push(Value { name: String::from(name), number, unit: String::from(unit), expect });
                if name == self.wait_result {
                    if let Some(wait) = self.wait.as_mut().filter(|wait| wait.result.is_none()) {
                        wait.result = Some(self.values.len() - 1);
                    }
                }
            }
            ["SUITE", _, "WAIT", _, until, length, result] => {
                let until = until.strip_prefix("until=").and_then(|ms| ms.parse().ok());
                let length = length.strip_prefix("for=").and_then(|ms| ms.parse().ok());
                if let (Some(until_ms), Some(for_ms), Some(result)) = (until, length, result.strip_prefix("result=")) {
                    self.own();
                    self.wait = Some(diagnostics::Wait { until_ms, for_ms, result: None });
                    self.wait_result = String::from(result);
                }
            }
            ["SUITE", _, "PULSES", _, every, limit, at] => {
                let every = every.strip_prefix("every=").and_then(|us| us.parse().ok());
                let limit = limit.strip_prefix("limit=").and_then(|us| us.parse().ok());
                let at: Option<Vec<i64>> = at.strip_prefix("at=")
                    .map(|list| list.split(',').filter(|us| !us.is_empty()).map(|us| us.parse().ok()).collect())
                    .unwrap_or(None);
                if let (Some(every), Some(limit), Some(at)) = (every, limit, at) {
                    self.own();
                    self.pulses = Some((every, limit, at));
                }
            }
            _ => {}
        }
    }
}

#[path = "suite_gpu_screen.rs"]
mod gpu_screen;

/// The suite's view of the display, when there is one to draw on.
#[path = "suite_live_frame.rs"]
mod live_frame;

struct Screen {
    gui:bool,
    stage_error: Option<String>,
    judged: Option<std::sync::Arc<JudgedFrame>>,
    timing:Option<FrameTiming>,
    fb: Option<PanelSurface>,
    gpu: Option<gpu_screen::GpuScreen>,
    /// Why the GPU view was last not drawn, so each failure is reported once.
    gpu_failure: Option<String>,
    /// Whether the live strip is drawn (see `/etc/breenix/suite-live`).
    live: bool,
    session_active: bool,
    /// Where the last full draw put the live strip.
    area: Option<LiveArea>,
}

impl Screen {
    /// Open the GPU text panel. Without a display the suite still prints its serial lines. On ARM64
    /// the GPU core is the display, and a suite without the run stage shows the GPU view
    /// (`docs/gui/gpu.md` section 2.5 retires the CPU panel there).
    fn open(gui: bool, gpu: bool) -> Screen {
        if gui {
            // The run stage presents on the GPU core and holds the display between cases;
            // each case's own process takes it while the case runs.
            let stage_error = graphics::take_over_display().err().map(|e| std::format!("initialize GUI display: {e}"));
            return Screen { gui, stage_error, ..Screen::empty() };
        }
        if gpu {
            let (result, caps) = crate::gpu::caps();
            if result == 0 && caps.backend == crate::gpu::abi::backend::GK208
                && caps.status == crate::gpu::abi::status::MISSING_CAPABILITY
                && caps.missing != 0 && caps.capability_origin(caps.missing) == 0 {
                // Admission-only native boot: no view context or display ownership
                // was acquired. Leave the owned native console in place.
                return Screen::empty();
            }
        }
        if gpu || cfg!(target_arch = "aarch64") {
            return Screen { gpu: Some(gpu_screen::GpuScreen::new()), ..Screen::empty() };
        }
        let fb = map_panel();
        let off = std::fs::read_to_string("/etc/breenix/suite-live").is_ok_and(|text| text.trim() == "off");
        Screen { live: fb.is_some() && !off, fb, ..Screen::empty() }
    }

    /// No display: no stage, framebuffer or GPU view, and no live strip.
    fn empty() -> Screen {
        Screen { gui: false, stage_error: None, judged: None, timing: None, fb: None, gpu: None, gpu_failure: None, live: false, session_active: false, area: None }
    }

    /// Before the memory record's first sample, create what the view keeps until its final
    /// panel: the run stage's or the GPU view's context and targets, as `open` has already
    /// mapped a framebuffer suite's display. Both samples then count it.
    fn prepare(&mut self) {
        if self.gui {
            let prepared = crate::suite_stage::prepare();
            self.stage_result(prepared);
        }
        if let Some(gpu) = self.gpu.as_mut() {
            let failed = gpu.open().err();
            if failed.is_some() && failed != self.gpu_failure {
                emit(&std::format!("gpu suite view not drawn: {}", failed.as_deref().unwrap_or("")));
            }
            self.gpu_failure = failed;
        }
    }

    fn stage_result(&mut self, result: Result<(), String>) {
        if let Err(error) = result {
            emit(&std::format!("GUI STAGE FAIL msg={}", plain(&error)));
            self.stage_error.get_or_insert(error);
        }
    }
    fn live_on(&self) -> bool { self.live && !self.session_active }

    fn release_for_session(&mut self) -> Result<(), String> {
        // Retain the root owner so startup cannot expose the console. A nested
        // runner already has a graphical owner below it: release that redundant
        // entry to leave room for its supervisor and compositor on the shared stack.
        let (result, modes) = crate::gpu::modes();
        if result != 0 { return Err(std::format!("session display depth: errno {}", -result)); }
        if modes.owner_depth > 1 {
            graphics::give_back_display().map_err(|e| std::format!("release nested runner display: {e}"))?;
        }
        self.session_active = true;
        Ok(())
    }
    fn reclaim_after_session(&mut self) -> Result<(), String> {
        graphics::take_over_display().map_err(|e| std::format!("reclaim runner display: {e}"))?;
        self.session_active = false;
        Ok(())
    }

    /// The live strip's readings: the clocks now and the case's records.
    fn with_live<R>(feed: &Feed, f: impl FnOnce(&Live<'_>) -> R) -> R {
        let now = monotonic_ns().unwrap_or(0);
        let realtime = time::now_realtime().map_or(0, |ts| ts.as_nanos());
        let values: Vec<Reading<'_>> = feed.values.iter()
            .map(|value| Reading { name: &value.name, number: value.number, unit: &value.unit, expect: value.expect })
            .collect();
        f(&Live {
            check: &feed.case,
            monotonic_ns: now as i64,
            realtime_ns: realtime as i64,
            check_ms: feed.started.map_or(0, |start| ((now - start) / 1_000_000) as i64),
            wait: feed.wait,
            values: &values,
            pulses: feed.pulses.as_ref().map(|(every_us, limit_us, at_us)| Pulses { every_us: *every_us, limit_us: *limit_us, at_us }),
            values_from: &feed.from,
            idle: &feed.idle,
        })
    }

    /// Redraw only the live strip and flush it.
    fn draw(&mut self, suite: &Suite, title: &str, subtitle: &str, states: &[Vec<State>], verdict: Verdict<'_>,
        feed: &Feed, only: Option<&str>) {
        if self.session_active { return; }
        if self.gui {
            self.stage_result(crate::suite_stage::draw(states));
            return;
        }
        if let Some(gpu) = self.gpu.as_mut() {
            // A GPU view failure is reported separately: without that view the suite cases still
            // run and fail naming the layers they need. A failure is reported once
            // each time it changes, on a line that is not a suite record.
            let shown = gpu.draw(states).err();
            if shown.is_some() && shown != self.gpu_failure {
                emit(&std::format!("gpu suite view not drawn: {}", shown.as_deref().unwrap_or("")));
            }
            self.gpu_failure = shown;
            return;
        }
        let live_on = self.live;
        let Some(fb) = self.fb.as_mut() else { return; };
        let details: Vec<Vec<String>> = states.iter()
            .map(|cases| cases.iter().map(|state| match state {
                State::Done(Outcome::Pass { ms }) => {
                    let mut text = String::new();
                    let _ = write!(text, "{ms} ms");
                    text
                }
                State::Done(Outcome::Fail { msg, .. } | Outcome::Skip { msg }) => msg.clone(),
                State::Pending | State::Running => String::new(),
            }).collect())
            .collect();
        let checks: Vec<Vec<Check<'_>>> = suite.categories.iter().zip(states).zip(&details)
            .map(|((category, cases), details)| category.cases.iter().zip(cases).zip(details)
                .filter(|((case, _), _)| only.is_none_or(|name| name == category.id || name == std::format!("{}/{}", category.id, case.id)))
                .map(|((case, state), detail)| Check {
                    name: case.id,
                    state: match state {
                        State::Pending => CheckState::Pending,
                        State::Running => CheckState::Running,
                        State::Done(Outcome::Pass { .. }) => CheckState::Ok(detail),
                        State::Done(Outcome::Fail { .. }) => CheckState::Fail(detail),
                        State::Done(Outcome::Skip { .. }) => CheckState::Skip(detail),
                    },
                }).collect())
            .collect();
        let headings: Vec<String> = suite.categories.iter().map(|category| category.title.to_uppercase()).collect();
        let groups: Vec<Group<'_>> = headings.iter().zip(&checks)
            .filter(|(_, checks)| !checks.is_empty())
            .map(|(title, checks)| Group { title, checks })
            .collect();
        self.area = Self::with_live(feed, |live| diagnostics::draw(fb, &Panel {
            title, subtitle, groups: &groups, output: &[], verdict, scored: true, live: live_on.then_some(live),
        }));
        flush_panel(fb);
    }
}

/// The text panel uses the GPU core's current display mode.
#[cfg(target_arch = "x86_64")]
fn map_panel() -> Option<PanelSurface> {
    match gpu_panel::GpuPanel::open() {
        Ok(panel) => Some(panel),
        Err(error) => { emit(&std::format!("suite panel not drawn: {error}")); None }
    }
}

#[cfg(not(target_arch = "x86_64"))]
fn map_panel() -> Option<PanelSurface> { None }

#[cfg(target_arch = "x86_64")]
fn flush_panel(panel: &mut PanelSurface) {
    if let Err(error) = panel.present() { emit(&std::format!("suite panel not drawn: {error}")); }
}

#[cfg(not(target_arch = "x86_64"))]
fn flush_panel(_: &mut PanelSurface) {}

#[cfg(test)]
mod judged_transport_tests {
    use super::*;
    static TRANSPORT: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn gpu_readback_round_trips_without_gui_and_refuses_changed_bytes() {
        let _serial = TRANSPORT.lock().unwrap();
        assert!(judged_transport_enabled(false, "gpu"));
        assert!(!judged_transport_enabled(false, "smoke"));
        JUDGED_ENABLED.store(false, Ordering::Relaxed);
        READBACK_ENABLED.store(true, Ordering::Relaxed);
        JUDGED_RUNNER.store(std::process::id() as u64, Ordering::Relaxed);
        JUDGED_SEQUENCE.store(u64::MAX - 7, Ordering::Relaxed);
        let _ = std::fs::remove_file(judged_path());
        let _ = CASE_NAME.set(String::from("transport/readback"));
        let first = [1, 2, 3, 0, 4, 5, 6, 17];
        judged_readback_owned(first.to_vec(), 2, 1).unwrap();
        let mut last = [7, 8, 9, 0, 10, 11, 12, 99];
        judged_readback(&last, 2, 1).unwrap();
        last[0] = 33; // the snapshot must not borrow the source
        assert!(!std::path::Path::new(&judged_path()).exists());
        publish_judged().unwrap();
        let encoded = std::fs::read(judged_path()).unwrap();
        let frame = collect_judged().unwrap().unwrap();
        let canonical = [7, 8, 9, 255, 10, 11, 12, 255];
        assert_eq!((frame.width, frame.height), (2, 1));
        assert_eq!(frame.pixels, canonical);
        assert_eq!(frame.sha256, libpixcheck::sha256(&canonical));
        assert_eq!(frame_hash(Some(&frame)), std::format!(" sha256={}", frame.sha256.iter().map(|b| std::format!("{b:02x}")).collect::<String>()));
        assert!(frame.expected.is_none());
        assert_eq!(frame.bound, 0);
        assert!(!std::path::Path::new(&judged_path()).exists());
        let mut changed = encoded;
        let colour = changed.len() - 4;
        changed[colour] ^= 1;
        std::fs::write(judged_path(), changed).unwrap();
        assert!(collect_judged().err().unwrap().contains("SHA-256"));
        assert!(!std::path::Path::new(&judged_path()).exists());
        assert!(judged_readback(&canonical[..7], 2, 1).is_err());
        assert!(judged_readback(&[], 0, 1).is_err());
        assert!(publish_judged().is_err(), "a consumed transport error must still fail publication");
        READBACK_ENABLED.store(false, Ordering::Relaxed);
    }

    #[test]
    fn a_case_publishes_once_and_keeps_its_independent_reference() {
        let _serial = TRANSPORT.lock().unwrap();
        JUDGED_ENABLED.store(true,Ordering::Relaxed);
        JUDGED_RUNNER.store(std::process::id() as u64,Ordering::Relaxed);
        JUDGED_SEQUENCE.store(u64::MAX-1,Ordering::Relaxed);
        let _=std::fs::remove_file(judged_path());
        let _=CASE_NAME.set(String::from("transport/one"));
        let actual=FrameBuf::new_filled(2,1,libgfx_ref::framebuf::Format::BGRX,libgfx_ref::color::Color::rgb(1,2,3)).unwrap();
        let expected=FrameBuf::new_filled(2,1,libgfx_ref::framebuf::Format::BGRX,libgfx_ref::color::Color::BLACK).unwrap();
        judged_with_reference(&actual,Some(&expected)).unwrap();
        assert!(judged(&expected).is_err(),"a later handoff must not replace the first");
        publish_judged().unwrap();
        let frame=collect_judged().unwrap().unwrap();
        assert_eq!(frame.pixels,[3,2,1,255,3,2,1,255]);
        assert_eq!(frame.expected.unwrap(),[0,0,0,255,0,0,0,255]);
        JUDGED_ENABLED.store(false,Ordering::Relaxed);
        assert!(collect_judged().unwrap().is_none());
    }

    #[test]
    fn comparison_bound_survives_transport() {
        let _serial = TRANSPORT.lock().unwrap();
        JUDGED_ENABLED.store(true,Ordering::Relaxed);
        JUDGED_RUNNER.store(std::process::id() as u64,Ordering::Relaxed);
        JUDGED_SEQUENCE.store(u64::MAX-2,Ordering::Relaxed);
        let _=std::fs::remove_file(judged_path());
        let _=CASE_NAME.set(String::from("transport/bound"));
        let frame=FrameBuf::new(2,1,libgfx_ref::framebuf::Format::BGRX).unwrap();
        judged_with_bound(&frame,Some(&frame),1).unwrap();
        assert!(!std::path::Path::new(&judged_path()).exists(),"snapshot hashing/publication must wait until the timer stops");
        publish_judged().unwrap();
        assert_eq!(collect_judged().unwrap().unwrap().bound,1);
        JUDGED_ENABLED.store(false,Ordering::Relaxed);
    }

    #[test]
    fn input_snapshot_keeps_handlers_and_rejects_changed_bytes() {
        let _serial = TRANSPORT.lock().unwrap();
        JUDGED_ENABLED.store(true,Ordering::Relaxed);
        JUDGED_RUNNER.store(std::process::id() as u64,Ordering::Relaxed);
        JUDGED_SEQUENCE.store(u64::MAX-3,Ordering::Relaxed);
        let path=std::format!("{}.input",judged_path());
        let _=std::fs::remove_file(&path);
        input_step(30,15,true,"button: Clicked");
        input_step(31,16,false,"");
        assert!(!std::path::Path::new(&path).exists(),"publication must wait for the case timer");
        publish_input().unwrap();
        let mut bytes=std::fs::read(&path).unwrap();
        let trace=collect_input().unwrap().unwrap();
        assert_eq!(trace.hit,"button: Clicked");
        assert_eq!(trace.points,[libgfx_ref::stage::InputPoint{x:30,y:15,pressed:true},libgfx_ref::stage::InputPoint{x:31,y:16,pressed:false}]);
        assert!(collect_input().unwrap().is_none());
        bytes[32]^=1;
        std::fs::write(&path,bytes).unwrap();
        assert!(collect_input().err().unwrap().contains("hash"));
        assert!(!std::path::Path::new(&path).exists());
        JUDGED_ENABLED.store(false,Ordering::Relaxed);
    }

    #[test]
    fn serial_value_snapshot_keeps_the_last_reading_and_checks_ownership_and_hash() {
        let _serial = TRANSPORT.lock().unwrap();
        JUDGED_ENABLED.store(true,Ordering::Relaxed);
        JUDGED_RUNNER.store(std::process::id() as u64,Ordering::Relaxed);
        JUDGED_SEQUENCE.store(u64::MAX-4,Ordering::Relaxed);
        let lines=(0..RECORDS_PER_CASE).map(|i|std::format!("SUITE breengel VALUE test/values count={i}px expect=0..12px\n")).collect::<String>();
        *VALUE_LINES.lock().unwrap()=lines.clone();
        publish_values().unwrap();
        let path=std::format!("{}.values",judged_path());
        let mut bytes=std::fs::read(&path).unwrap();
        assert_eq!(&bytes[32..],lines.as_bytes());
        let values=collect_values("breengel","test/values").unwrap();
        assert_eq!(values.len(),RECORDS_PER_CASE as usize);
        assert_eq!(values.last().unwrap().number,11);
        assert_eq!(values.last().unwrap().expect,Some((0,12)));
        std::fs::write(&path,&bytes).unwrap();
        assert!(collect_values("breengel","another/case").is_err());
        bytes[32]^=1;std::fs::write(&path,bytes).unwrap();
        assert!(collect_values("breengel","test/values").err().unwrap().contains("hash"));
        assert!(!std::path::Path::new(&path).exists());
        VALUE_LINES.lock().unwrap().clear();
        JUDGED_ENABLED.store(false,Ordering::Relaxed);
    }

    #[test]
    fn changed_truncated_and_noncanonical_snapshots_are_rejected() {
        let _serial = TRANSPORT.lock().unwrap();
        JUDGED_ENABLED.store(true, Ordering::Relaxed);
        JUDGED_RUNNER.store(std::process::id() as u64, Ordering::Relaxed);
        JUDGED_SEQUENCE.store(u64::MAX, Ordering::Relaxed);
        let pixels = [1u8, 2, 3, 255];
        let mut snapshot = Vec::from(&b"JDG1"[..]);
        snapshot.extend_from_slice(&1u32.to_le_bytes());
        snapshot.extend_from_slice(&1u32.to_le_bytes());
        snapshot.extend_from_slice(&libpixcheck::sha256(&pixels));
        snapshot.extend_from_slice(&pixels);
        std::fs::write(judged_path(), &snapshot).unwrap();
        let frame = collect_judged().unwrap().unwrap();
        assert_eq!((frame.width, frame.height), (1, 1));
        assert_eq!(frame.pixels, pixels);
        assert!(collect_judged().unwrap().is_none(), "collected evidence must be removed");

        let mut changed = snapshot.clone();
        changed[44] ^= 1;
        std::fs::write(judged_path(), &changed).unwrap();
        assert!(collect_judged().err().unwrap().contains("SHA-256"));
        assert!(!std::path::Path::new(&judged_path()).exists());

        std::fs::write(judged_path(), &snapshot[..47]).unwrap();
        assert!(collect_judged().err().unwrap().contains("length"));

        let mut noncanonical = snapshot;
        noncanonical[47] = 0;
        let digest = libpixcheck::sha256(&noncanonical[44..]);
        noncanonical[12..44].copy_from_slice(&digest);
        std::fs::write(judged_path(), &noncanonical).unwrap();
        assert!(collect_judged().err().unwrap().contains("canonical"));
    }
}

/// Validate the live runner stage against its stored CASE records and scanout.
pub fn showcase_check(name:&str)->CaseResult {crate::suite_stage::showcase_check(name)}

/// Same UI-clock boundary used for a stage fixture and the live stage.
pub fn render_stage_at_ui_time(fb: &mut FrameBuf, run: &mut libgfx_ref::stage::Run<'_>) -> Result<(), libgfx_ref::stage::StageError> {
    crate::suite_stage::render_at_ui_time(fb, run, 0)
}

#[cfg(test)]
#[path = "../../../tests/suite_screen_test.rs"]
mod screen_tests;

#[path = "suite_screen.rs"]
mod screen;

#[path = "suite_perturb.rs"]
mod perturb;

#[path = "suite_intent.rs"]
mod intent;

#[cfg(test)]
#[path = "../../../tests/suite_intent_test.rs"]
mod intent_tests;

#[cfg(test)]
#[path = "../../../tests/suite_record_write_test.rs"]
mod record_write_tests;

/// Record a whole-scanout checkpoint after a completed present. Names are lowercase
/// hyphenated words; `end` and `intent` are reserved. Performance cases cannot call it.
/// The runner prints the digest after CASE, independently of the case verdict.
pub fn screen_checkpoint(name: &str) -> CaseResult { screen::checkpoint(name) }

/// Preserve a scanout just before its helper is reaped; failures stay on the SCREEN path.
pub fn screen_before_helper_drop() { screen::before_helper_drop(); }

/// Offer a whole bound scanout's exact judged bytes for an end checkpoint.
pub fn screen_judged_readback(pixels: &[u8], record: &[u8; crate::gpu::abi::record::SIZE]) {
    screen::judged_readback(pixels, record);
}
