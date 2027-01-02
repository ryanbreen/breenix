//! The breengel suite: BreenGL's 2D library (shapes, blits, clipping and alpha; TrueType and
//! bitmap text; font, inflate, BMP and PNG parsing; widgets, text entry and animated icons)
//! and the kernel window interface, compositor and display observation path, measured
//! against the written contract, `docs/gui/breengel.md` (docs/suites/breengel.json).
//!
//! Every case cites the contract section it checks, in its failure message. Expected values
//! come from the contract's literal tables and formulas (typed here by hand), from fixtures
//! built in this file from those tables, or from a lower layer whose own cases certify it
//! first; the code under test never computes its own expectation.
//!
//! Surface cases draw into memory with a `PROT_NONE` guard page after the pixels and a
//! sentinel pattern in every row's padding and before the first row, and check both. A call
//! that can crash or run away (extreme coordinates, malformed input) runs in a forked child
//! with a deadline, so the case reports which call failed and how.
//!
//! A case whose layer does not exist fails with a message naming the missing piece and its
//! section. The kernel window interface is probed through its `VERSION` op: without it the
//! case says so; with it, a case whose checks are not written here fails saying that, so no
//! case passes for want of a layer.
extern crate alloc;

pub mod console_picture;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;

use libbreenix::crypto::sha256::sha256;
use libbreenix::process::{self, WNOHANG};
use breenix_suite::suite::{case, category, fail, suite, value, CaseResult, Suite};
use libbreenix::syscall::raw;
use libbreenix::{io, memory, signal, time};

use libbui::input::{InputState, WidgetEvent};
use libbui::rect::Rect;
use libbui::shortcut::Shortcut;
use libbui::theme::Theme;
use libbui::widget::button::Button;
use libbui::widget::checkbox::Checkbox;
use libbui::widget::file_picker::FilePicker;
use libbui::widget::menu_bar::{Menu, MenuBar, MenuEvent, MenuItem};
use libbui::widget::scroll_bar::ScrollBar;
use libbui::widget::slider::Slider;
use libbui::widget::tab_bar::{TabBar, TabEvent};
use libgfx_ref::color::Color;
use libgfx_ref::framebuf::FrameBuf;
use libgfx_ref::font as font5x7;
use libicon::icon::{Icon, IconBase, IconMouse, IconState};
use libicon::icons::{arrow::ArrowIcon, home::HomeIcon, save::SaveIcon, search::SearchIcon};
use libicon::particles::{Particle, ParticlePool};
use libicon::physics::Spring;

/// Counts every allocation the suite's process makes, and the bytes it frees, so "before any
/// allocation", the parsers' allocation bounds (contract section 7) and an owned surface's
/// release can be measured in the guest.
struct Counting;
static ALLOC_CALLS: AtomicU64 = AtomicU64::new(0);
static ALLOC_BYTES: AtomicU64 = AtomicU64::new(0);
static FREE_BYTES: AtomicU64 = AtomicU64::new(0);

// SAFETY: every call is forwarded unchanged to the system allocator; only counters are added.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOC_CALLS.fetch_add(1, Relaxed);
        ALLOC_BYTES.fetch_add(layout.size() as u64, Relaxed);
        let pointer = System.alloc(layout);
        #[cfg(target_arch = "x86_64")]
        gt710_allocs::allocated(pointer, layout.size(), layout.align());
        pointer
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        FREE_BYTES.fetch_add(layout.size() as u64, Relaxed);
        #[cfg(target_arch = "x86_64")]
        gt710_allocs::deallocated(ptr, layout.size(), layout.align());
        System.dealloc(ptr, layout)
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        ALLOC_CALLS.fetch_add(1, Relaxed);
        ALLOC_BYTES.fetch_add(layout.size() as u64, Relaxed);
        let pointer = System.alloc_zeroed(layout);
        #[cfg(target_arch = "x86_64")]
        gt710_allocs::allocated(pointer, layout.size(), layout.align());
        pointer
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOC_CALLS.fetch_add(1, Relaxed);
        ALLOC_BYTES.fetch_add(new_size as u64, Relaxed);
        FREE_BYTES.fetch_add(layout.size() as u64, Relaxed);
        let pointer = System.realloc(ptr, layout, new_size);
        #[cfg(target_arch = "x86_64")]
        gt710_allocs::reallocated(ptr, layout.size(), layout.align(), pointer, new_size);
        pointer
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// A case whose judged frame goes to the runner (`judged_case`): the table entry for `$run`.
macro_rules! pictured {
    ($id:literal, $title:literal, $run:ident $(,)?) => {
        breenix_suite::suite::case($id, $title, {
            fn run() -> breenix_suite::suite::CaseResult {
                crate::judged_case($run)
            }
            run
        })
    };
}

#[cfg(target_arch = "x86_64")]
#[path = "../gt710_heap.rs"]
mod gt710_heap;
#[cfg(target_arch = "x86_64")]
#[path = "../gt710_allocs.rs"]
mod gt710_allocs;
#[cfg(target_arch = "x86_64")]
#[path = "../gt710_cpu.rs"]
mod gt710_cpu;
#[cfg(target_arch = "x86_64")]
#[path = "../gt710_artifacts.rs"]
mod gt710_artifacts;
#[cfg(target_arch = "x86_64")]
#[path = "../gt710_artifacts/pictures.rs"]
mod native_pictures;
#[cfg(target_arch = "x86_64")]
static NATIVE_PICTURES: Mutex<native_pictures::Pictures> = Mutex::new(native_pictures::Pictures::new());
#[cfg(target_arch = "x86_64")]
static PICTURE_UPLOADS: AtomicU64 = AtomicU64::new(0);

mod images;
mod raster;
mod sizes;
mod gpu_checks;
mod show;
mod stage_fixtures;
mod stage_painter;
mod fixed_stage_picture;
mod stage_serial;
mod display_regressions;
use libgfx_ref::stage;
mod widgets;
mod backend_row;
mod window_cases;

use breenix_suite::suite::Case;

// Each lane's module exports its own case tables. A category whose cases come from more
// than one module is joined here in manifest order.

/// The number of cases in `parts`.
const fn total(parts: &[&[Case]]) -> usize {
    let mut n = 0;
    let mut i = 0;
    while i < parts.len() {
        n += parts[i].len();
        i += 1;
    }
    n
}

/// The cases of `parts`, in order, as one table.
const fn join<const N: usize>(parts: &[&[Case]]) -> [Case; N] {
    let mut out = [const { case("", "", unjoined) }; N];
    let (mut k, mut i) = (0, 0);
    while i < parts.len() {
        let mut j = 0;
        while j < parts[i].len() {
            let c = &parts[i][j];
            out[k] = Case { id: c.id, title: c.title, run: c.run, checks: c.checks, collects: c.collects, supervisor: c.supervisor };
            k += 1;
            j += 1;
        }
        i += 1;
    }
    assert!(k == N, "a joined case table has the wrong length");
    out
}

/// Never run: `join` fills every slot, and asserts so at compile time.
fn unjoined() -> CaseResult {
    fail("an empty case-table slot")
}

const TEXT_PARTS: &[&[Case]] = &[raster::TEXT, widgets::FONTWATCH];
static TEXT: [Case; total(TEXT_PARTS)] = join(TEXT_PARTS);

const COMPOSITION_PARTS: &[&[Case]] = &[window_cases::COMPOSITION, show::COMPOSITION];
static COMPOSITION: [Case; total(COMPOSITION_PARTS)] = join(COMPOSITION_PARTS);

const PANEL_PARTS: &[&[Case]] = &[show::PANEL, window_cases::PANEL];
static PANEL: [Case; total(PANEL_PARTS)] = join(PANEL_PARTS);

static SUITE: Suite = native_evidence(suite("breengel", "BreenGL graphics library", &[
    category("raster", "shapes, blits, clipping & alpha", raster::RASTER),
    category("text", "TrueType & bitmap text", &TEXT),
    category("font-parser", "font parsing safety", raster::FONT_PARSER),
    category("inflate", "clean-room inflate", images::INFLATE),
    category("bmp", "BMP images", images::BMP),
    category("png-decode", "PNG decoding", images::PNG_DECODE),
    category("png-encode", "PNG encoding", images::PNG_ENCODE),
    category("widgets", "widgets", widgets::WIDGETS),
    category("text-entry", "text fields, focus & file picker", widgets::TEXT_ENTRY),
    category("icons", "animated icons", widgets::ICONS),
    category("sizes", "drawing at the sizes of a window", sizes::SIZES),
    category("windows", "window lifecycle on every target", window_cases::WINDOWS),
    category("isolation", "window authority & EFAULT safety", window_cases::ISOLATION),
    category("composition", "commit, composition & present", &COMPOSITION),
    category("events", "window input events", window_cases::EVENTS),
    category("scanout", "display observation on every target", window_cases::SCANOUT),
    category("panel", "suite & probe panels", &PANEL),
]).gui());

const fn native_evidence(suite: Suite) -> Suite {
    #[cfg(target_arch = "x86_64")]
    { suite.with_case_observer(heap_boundary).with_judged_observer(judged_picture).with_finalizer(final_upload) }
    #[cfg(not(target_arch = "x86_64"))]
    { suite }
}

#[cfg(target_arch = "x86_64")]
fn evidence<T>(result: Result<T, String>) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(reason) => {
            let (bytes, uploads) = gt710_artifacts::totals();
            println!("GT710_BREENGL_REFUSED bytes={bytes} uploads={uploads} reason={reason}");
            None
        }
    }
}

#[cfg(target_arch = "x86_64")]
fn heap_boundary(index: usize, total: usize, name: &str) {
    gt710_heap::boundary(index, total, name);
    gt710_allocs::boundary(index);
    gt710_cpu::boundary(index, name);
}

#[cfg(target_arch = "x86_64")]
fn judged_picture(name: &str, frame: &breenix_suite::suite::JudgedFrame, failed: bool) {
    let mut pictures = NATIVE_PICTURES.lock().expect("native picture store lock");
    evidence(pictures.record(name, failed, frame.width, frame.height, &frame.pixels, frame.sha256, &mut |data| {
        let index = PICTURE_UPLOADS.load(Relaxed);
        gt710_artifacts::transfer(data, &format!("/pictures/{index}"))?;
        let digest: String = sha256(data).iter().map(|b| format!("{b:02x}")).collect();
        println!("GT710_BREENGL_CHUNK {index} {} {digest}", data.len());
        PICTURE_UPLOADS.fetch_add(1, Relaxed);
        Ok(())
    }));
}

#[cfg(target_arch = "x86_64")]
fn final_upload() {
    let Some(allocations) = evidence(gt710_allocs::encode()) else { return; };
    let (status, caps) = libbreenix::gpu::caps();
    let resources = (status == 0 && caps.backend == libbreenix::gpu::abi::backend::GK208).then_some(&caps);
    let Some(heap) = evidence(gt710_heap::encode()) else { return; };
    let pictures = NATIVE_PICTURES.lock().expect("native picture store lock");
    let manifest = evidence(pictures.manifest()).unwrap_or_default();
    evidence(gt710_artifacts::upload_slot_records(resources, true, &heap, &manifest, &allocations));
    let (bytes, uploads) = gt710_artifacts::totals();
    let count = manifest.iter().filter(|&&b| b == b'\n').count();
    println!("GT710_BREENGL_TOTAL bytes={bytes} uploads={uploads} picture_bytes={} pictures={count} unique={}", pictures.bytes, pictures.unique);
}

fn prepare() -> Result<(), String> {
    #[cfg(target_arch = "x86_64")]
    {
        gt710_allocs::prepare()?;
        gt710_cpu::prepare();
        gt710_heap::prepare(SUITE.categories.iter().map(|c| c.cases.len()).sum())?;
        NATIVE_PICTURES.lock().map_err(|_| "native picture store lock")?.prepare()?;
        let _ = libbreenix::gpu::caps();
        gt710_artifacts::upload()?;
    }
    breenix_suite::suite::set_painter(Box::new(stage_painter::StagePainter::new()));
    if let Err(error) = prepare_raster_audit() {
        std::env::set_var("BREENIX_RASTER_AUDIT_ERROR", error);
    }
    // The suite exercises scale-2 mechanics. On exit the display owner releases the mode.
    show::scale2_mode().map(|_| ()).map_err(|error| format!("scale-2 display setup: {error:?}"))
}

fn main() {
    SUITE.setup(prepare);
    SUITE.run()
}

// claim-lint:ok: docs/gui/breengel.md specifies this assertion; the GPU lanes supply its implementation.
// Setup must always reach the table. Accounting cases report a missing directory
// as a failure if preparation fails; setup cannot terminate the suite instead.
// This only names the directory: a later suite's sequence reset removes what exists
// before its START, so the raster cases create it when they record (gpu_checks).
fn prepare_raster_audit() -> Result<(), String> {
    // Filtered runs without the category auditor need no records or directory.
    let args:Vec<_>=std::env::args().collect();
    if args.windows(2).any(|pair|pair[0]=="--case" && pair[1] != "raster" && pair[1] != "raster/cpu-pixels-zero") {
        return Ok(());
    }
    let pid=process::getpid().map_err(|e|format!("suite pid: {e:?}"))?;
    let directory=format!("/tmp/breengel-raster-audit-{}",pid.raw());
    std::env::set_var("BREENIX_RASTER_AUDIT",directory);
    Ok(())
}

// ---------------------------------------------------------------------------------------
// Shared harness (owned by the raster lane; every module reaches it through `use crate::*`)
// ---------------------------------------------------------------------------------------

/// The contract document every message cites.
const CONTRACT: &str = "docs/gui/breengel.md";

/// Fail with a check's own message, citing its section.
fn at(section: &str, msg: impl AsRef<str>) -> CaseResult {
    fail(format!("{} ({CONTRACT} section {section})", msg.as_ref()))
}

fn ensure(cond: bool, section: &str, msg: impl AsRef<str>) -> CaseResult {
    if cond { Ok(()) } else { at(section, msg) }
}

fn errno_name(errno: i64) -> String {
    let name = match errno {
        1 => "EPERM", 2 => "ENOENT", 3 => "ESRCH", 4 => "EINTR", 5 => "EIO", 9 => "EBADF",
        11 => "EAGAIN", 12 => "ENOMEM", 13 => "EACCES", 14 => "EFAULT", 16 => "EBUSY",
        22 => "EINVAL", 24 => "EMFILE", 38 => "ENOSYS", 110 => "ETIMEDOUT",
        _ => return format!("errno {errno}"),
    };
    name.to_string()
}

/// A raw system call's return described for a message.
fn outcome(ret: i64) -> String {
    if (-4095..0).contains(&ret) { format!("failed with {}", errno_name(-ret)) } else { format!("returned {ret}") }
}

const SYS_FB_INFO: u64 = 410;
const SYS_FB_DRAW: u64 = 411;
const SYS_FB_MMAP: u64 = 412;
const SYS_WINDOW: u64 = 414;
const SYS_TEST_CONTROL: u64 = 415;
const SYS_TAKE_OVER_DISPLAY: u64 = libbreenix::syscall::nr::TAKE_OVER_DISPLAY;
const SYS_GIVE_BACK_DISPLAY: u64 = libbreenix::syscall::nr::GIVE_BACK_DISPLAY;

/// `window(VERSION)` (contract section 17.1): 2 when the interface exists.
fn window_version() -> i64 {
    // SAFETY: op 0 takes no argument; the kernel reads no memory.
    unsafe { raw::syscall3(SYS_WINDOW, 0, 0, 0) as i64 }
}

/// `test_control(STATE)` (contract section 21): 1 when suite-mode test controls are latched on.
fn test_control_state() -> i64 {
    // SAFETY: op 0 takes no argument.
    unsafe { raw::syscall3(SYS_TEST_CONTROL, 0, 0, 0) as i64 }
}

// ---------------------------------------------------------------------------------------
// Judged frames: the runner's stage shows exactly the frame a verdict judged. A `Guarded`
// surface whose pixels were read for a verdict keeps a copy of itself here when it is
// dropped, inside a `pictured!` case; the last one is handed to the runner
// (`suite::judged`, with its SHA-256 on the CASE line) when the case ends, or when the
// isolated child that judged it exits.
// ---------------------------------------------------------------------------------------

/// Set while a `pictured!` case runs (inherited by its isolated children).
static PICTURES: AtomicBool = AtomicBool::new(false);

/// The last judged frame: width, height and canonical BGRX pixels.
static EXPLICIT_FRAME: AtomicBool = AtomicBool::new(false);
static LAST_JUDGED: Mutex<Option<(usize, usize, Vec<u8>, Option<Vec<u8>>)>> = Mutex::new(None);

/// Snapshot a directly compared canonical screen at the comparison point.
pub(crate) fn remember_frame(pixels:&[u8],width:usize,height:usize,reference:Option<Vec<u8>>) {
    if !PICTURES.load(Relaxed){return;}
    EXPLICIT_FRAME.store(true,Relaxed);
    let mut actual=pixels[..width*height*4].to_vec();for p in actual.chunks_exact_mut(4){p[3]=255;}
    *LAST_JUDGED.lock().unwrap_or_else(|e|e.into_inner())=Some((width,height,actual,reference));
}

/// Exit-status bit an isolated child sets when it handed a judged frame to the runner, so
/// the parent's own older frame is not handed after it.
const HANDED_FRAME: i32 = 2;

/// Run a case, then hand its last judged frame to the runner. A failed hand-off fails a
/// case that passed; a failed case keeps its own message.
fn judged_case(run: fn() -> CaseResult) -> CaseResult {
    PICTURES.store(true, Relaxed);
    EXPLICIT_FRAME.store(false,Relaxed);
    let audit=gpu_checks::audit_begin();
    let result = run();
    gpu_checks::audit_finish(audit);
    match (hand_off_judged(), result) {
        (Err(msg), Ok(())) => fail(msg),
        (_, result) => result,
    }
}

thread_local! {
    /// The target of the latest surface a check read, kept past its case's scope: when it
    /// holds exactly the frame handed to the runner, the stage samples it (ruling B36).
    static KEPT: std::cell::RefCell<Option<libgfx::surface::Surface>> = const { std::cell::RefCell::new(None) };
}

/// Keep `surface` as the candidate GPU source of the judged frame.
pub(crate) fn keep_judged_surface(surface: libgfx::surface::Surface) {
    KEPT.with(|k| *k.borrow_mut() = Some(surface));
}

/// Publish the kept surface as a window for the stage's pictures when it holds exactly the
/// `width` x `height` judged `pixels`. Its window lives until this process exits, after the
/// runner has sampled it; any failure here only leaves the frame without a GPU picture.
fn publish_picture(width: usize, height: usize, pixels: &[u8]) {
    use window_cases::kit::{full, W};
    let Some(kept) = KEPT.with(|k| k.borrow_mut().take()) else { return };
    if (kept.width(), kept.height()) != (width, height) {
        return;
    }
    // A test point the case left armed is not for this hand-off's GPU work.
    let _ = libbreenix::gpu::tc_disarm_all();
    let mut back = vec![0u8; width * height * 4];
    if kept.read(&mut back, width * 4).is_err() || back.chunks_exact(4).zip(pixels.chunks_exact(4)).any(|(a, b)| a[..3] != b[..3]) {
        return;
    }
    let published = (|| -> Option<W> {
        let w = W::new(width as u32, height as u32, 2).ok()?;
        if w.register(b"judged frame") < 0 {
            return None;
        }
        let a = w.acquire(2_000_000_000).ok()?;
        let mut front = libgfx::surface::Surface::from_window_target(w.c.buffer[a.buffer as usize], width, height).ok()?;
        libgfx::blit::blit(&mut front, &kept, 0, 0);
        front.wait().ok()?;
        w.commit(a.buffer, &[full(&w.c)]).ok()?;
        Some(w)
    })();
    if let Some(w) = published {
        breenix_suite::suite::judged_picture_window(w.id(), width as u32, height as u32);
        std::mem::forget(w);
    }
}

/// Hand the last judged frame, if any, to the runner; whether one was handed.
fn hand_off_judged() -> Result<bool, String> {
    let Some((width, height, mut pixels, mut expected)) = LAST_JUDGED.lock().unwrap_or_else(|e| e.into_inner()).take() else {
        return Ok(false);
    };
    // SAFETY: `pixels` holds width × height canonical BGRX pixels and outlives the surface.
    let frame = unsafe { FrameBuf::from_raw(pixels.as_mut_ptr(), width, height, width * 4, 4, true) }
        .map_err(|e| format!("the judged {width} x {height} frame is not a valid surface: {e}"))?;
    let reference=expected.as_mut().map(|bytes|unsafe{FrameBuf::from_raw(bytes.as_mut_ptr(),width,height,width*4,4,true).unwrap()});
    breenix_suite::suite::judged_with_reference(&frame,reference.as_ref()).map_err(|e| format!("handing the judged frame to the runner failed: {e:?}"))?;
    publish_picture(width, height, &pixels);
    Ok(true)
}

/// Nested probes return their snapshot to the case; only the case publishes to the runner.
fn export_isolated_frame(path:&str)->Result<bool,String> {
    use std::io::Write;
    let Some((w,h,pixels,reference))=LAST_JUDGED.lock().unwrap_or_else(|e|e.into_inner()).take() else{return Ok(false);};
    let mut file=std::fs::OpenOptions::new().write(true).create_new(true).open(path).map_err(|e|e.to_string())?;
    for n in [w as u32,h as u32,u32::from(reference.is_some())]{file.write_all(&n.to_le_bytes()).map_err(|e|e.to_string())?;}
    file.write_all(&pixels).map_err(|e|e.to_string())?;
    if let Some(r)=reference{file.write_all(&r).map_err(|e|e.to_string())?;}Ok(true)
}
fn import_isolated_frame(path:&str)->Result<(),String> {
    let bytes=std::fs::read(path).map_err(|e|e.to_string())?;
    if bytes.len()<12{return Err("isolated frame header truncated".into());}
    let word=|i:usize|u32::from_le_bytes(bytes[i..i+4].try_into().unwrap()) as usize;
    let (w,h,has)=(word(0),word(4),word(8));
    if w==0 || h==0 || w>16384 || h>16384 || has>1 {return Err("isolated frame geometry invalid".into());}
    let size=w*h*4;
    if bytes.len()!=12+size*(1+has){return Err("isolated frame length invalid".into());}
    if bytes[12..].chunks_exact(4).any(|p|p[3]!=255){return Err("isolated frame is not canonical".into());}
    *LAST_JUDGED.lock().unwrap_or_else(|e|e.into_inner())=Some((w,h,bytes[12..12+size].to_vec(),if has==1{Some(bytes[12+size..].to_vec())}else{None}));
    Ok(())
}

/// Run `f` in a forked child, which reports its own result; a crash or a child that runs
/// past `limit_ms` is reported as such. Output a case needs goes back as the message. A
/// frame the child judged goes to the runner when it exits.
fn isolated(what: &str, limit_ms: u64, f: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    let (rd, wr) = io::pipe().map_err(|e| format!("pipe: {e}"))?;
    static PROBE_SEQUENCE:AtomicU64=AtomicU64::new(0);
    let path=format!("/dev/shm/isolated-frame-{}-{}",process::getpid().map_err(|e|e.to_string())?.raw(),PROBE_SEQUENCE.fetch_add(1,Relaxed));
    if let Err(e)=std::fs::remove_file(&path){if e.kind()!=std::io::ErrorKind::NotFound{return Err(e.to_string());}}
    struct FrameFile<'a>(&'a str);
    impl Drop for FrameFile<'_> { fn drop(&mut self) { let _=std::fs::remove_file(self.0); } }
    let _frame_file=FrameFile(&path);
    let mut callback=Some(f);
    let mut body=|| {
        LAST_JUDGED.lock().unwrap_or_else(|e|e.into_inner()).take();
        EXPLICIT_FRAME.store(false,Relaxed);
        let audit=gpu_checks::audit_begin();
        let result=callback.take().unwrap()();
        gpu_checks::audit_finish(audit);
        let handed=export_isolated_frame(&path);
        let frame=if matches!(handed,Ok(true)){HANDED_FRAME}else{0};
        match result.and(handed.map(|_|())) {
            Ok(())=>frame,
            Err(msg)=>{let _=io::write(wr,msg.as_bytes());1|frame}
        }
    };
    let pid=breenix_suite::suite::spawn(&[(wr,wr)],breenix_suite::suite::Run::Call(&mut body)).map_err(|e|format!("spawn: {e}"))?;
            let _ = io::close(wr);
            let pid = pid.raw() as i32;
            let start = now_ms();
            let mut status = 0;
            let exited = loop {
                match process::waitpid(pid, &mut status, WNOHANG) {
                    Ok(p) if p.raw() != 0 => break true,
                    Ok(_) => {}
                    Err(e) => return Err(format!("waitpid: {e}")),
                }
                if now_ms() - start > limit_ms {
                    let _ = signal::kill(pid, signal::SIGKILL);
                    let _ = process::waitpid(pid, &mut status, 0);
                    break false;
                }
                let _ = time::sleep_ms(1);
            };
            let mut msg = Vec::new();
            let mut buf = [0u8; 512];
            while let Ok(n) = io::read(rd, &mut buf) {
                if n == 0 { break; }
                msg.extend_from_slice(&buf[..n]);
            }
            let _ = io::close(rd);
            let msg = String::from_utf8_lossy(&msg).into_owned();
            let code = if process::wifexited(status) { Some(process::wexitstatus(status)) } else { None };
            if code.is_some_and(|c| c & HANDED_FRAME != 0) {
                // The child's frame is newer than any this process holds.
                let imported=import_isolated_frame(&path);
                let _=std::fs::remove_file(&path);
                imported?;
            }
            let _=std::fs::remove_file(&path);
            if !exited {
                Err(format!("{what} did not finish within {limit_ms} ms"))
            } else if process::wifsignaled(status) {
                Err(format!("{what} crashed with signal {}", process::wtermsig(status)))
            } else if code.is_some_and(|c| c & !HANDED_FRAME == 0) {
                Ok(())
            } else {
                Err(if msg.is_empty() { format!("{what} failed without a message") } else { msg })
            }
}

fn now_ms() -> u64 {
    time::now_monotonic().map(|t| (t.as_nanos() / 1_000_000) as u64).unwrap_or(0)
}

const PAGE: usize = 4096;

/// A surface in its own mapping: a sentinel run before the first row, a sentinel in each
/// row's padding, and a `PROT_NONE` guard page right after the last row's last byte.
struct Guarded {
    map: *mut u8,
    map_len: usize,
    base: *mut u8,
    width: usize,
    height: usize,
    stride: usize,
    bpp: usize,
    bgr: bool,
    lead: usize,
    /// Whether a check has read its pixels: such a surface is a judged frame.
    read: Cell<bool>,
    reference: std::cell::RefCell<Option<Vec<u8>>>,
}

const LEAD_BYTES: usize = 64;

fn sentinel(row: usize, i: usize) -> u8 {
    (0xA5 ^ (row as u8).wrapping_mul(29) ^ (i as u8).wrapping_mul(7)) | 1
}

impl Guarded {
    fn new(width: usize, height: usize, stride: usize, bpp: usize, bgr: bool) -> Guarded {
        let bytes = stride * height;
        let body = (bytes + LEAD_BYTES).div_ceil(PAGE) * PAGE;
        let map_len = body + PAGE;
        let map = memory::mmap(core::ptr::null_mut(), map_len, memory::PROT_READ | memory::PROT_WRITE,
            memory::MAP_PRIVATE | memory::MAP_ANONYMOUS, -1, 0).expect("mmap for a guarded surface");
        // SAFETY: the mapping is `map_len` bytes; the guard is its last page.
        unsafe {
            memory::mprotect(map.add(body), PAGE, memory::PROT_NONE).expect("mprotect guard page");
        }
        // The pixels end at the guard; with stride a multiple of 4 the base stays aligned.
        let base = unsafe { map.add(body - bytes) };
        let lead = body - bytes;
        let mut g = Guarded { map, map_len, base, width, height, stride, bpp, bgr, lead, read: Cell::new(false), reference:std::cell::RefCell::new(None) };
        g.reset(Color::rgb(0, 0, 0));
        g
    }

    /// A 4-byte canonical BGRX surface with no padding.
    fn bgrx(width: usize, height: usize) -> Guarded {
        Guarded::new(width, height, width * 4, 4, true)
    }

    /// Fill every pixel with `c` (X byte 0xFF) and rewrite every sentinel.
    fn reset(&mut self, c: Color) {
        // SAFETY: all offsets lie in the mapping's writable part.
        unsafe {
            for i in 0..self.lead {
                *self.map.add(i) = sentinel(usize::MAX, i);
            }
            for y in 0..self.height {
                let row = self.base.add(y * self.stride);
                for x in 0..self.width {
                    let p = row.add(x * self.bpp);
                    let (b0, b1, b2) = if self.bgr { (c.b, c.g, c.r) } else { (c.r, c.g, c.b) };
                    *p = b0;
                    *p.add(1) = b1;
                    *p.add(2) = b2;
                    if self.bpp == 4 {
                        *p.add(3) = 0xFF;
                    }
                }
                for i in self.width * self.bpp..self.stride {
                    *row.add(i) = sentinel(y, i);
                }
            }
        }
    }

    fn fb(&self) -> FrameBuf {
        // SAFETY: base addresses stride * height writable bytes that outlive the FrameBuf,
        // which is used only while this Guarded is alive.
        unsafe { FrameBuf::from_raw(self.base, self.width, self.height, self.stride, self.bpp, self.bgr).expect("a guarded surface is valid") }
    }

    /// The pixel's colour channels, decoded by the surface's channel order.
    fn rgb(&self, x: usize, y: usize) -> [u8; 3] {
        self.read.set(true);
        // SAFETY: x < width, y < height by the callers.
        unsafe {
            let p = self.base.add(y * self.stride + x * self.bpp);
            if self.bgr { [*p.add(2), *p.add(1), *p] } else { [*p, *p.add(1), *p.add(2)] }
        }
    }

    fn color(&self, x: usize, y: usize) -> Color {
        let [r, g, b] = self.rgb(x, y);
        Color::rgb(r, g, b)
    }

    fn x_byte(&self, x: usize, y: usize) -> u8 {
        self.read.set(true);
        // SAFETY: as for rgb, on a 4-byte surface.
        unsafe { *self.base.add(y * self.stride + x * self.bpp + 3) }
    }

    /// Every sentinel is intact: the run before the first row and each row's padding.
    fn sentinels(&self) -> Result<(), String> {
        // SAFETY: the offsets are inside the mapping.
        unsafe {
            for i in 0..self.lead {
                if *self.map.add(i) != sentinel(usize::MAX, i) {
                    return Err(format!("the sentinel {} bytes before the first row was overwritten", self.lead - i));
                }
            }
            for y in 0..self.height {
                let row = self.base.add(y * self.stride);
                for i in self.width * self.bpp..self.stride {
                    if *row.add(i) != sentinel(y, i) {
                        return Err(format!("row {y}'s padding byte {} was overwritten", i - self.width * self.bpp));
                    }
                }
            }
        }
        Ok(())
    }

    /// Hand this surface, as it is now, to the runner as the case's judged frame (section
    /// 23.8): the surface a check decides on, never a control or reference read beside it. A
    /// judged frame is kept whatever surfaces are dropped after it, failure unwinding included.
    fn judge(&self) {
        if !PICTURES.load(Relaxed) || self.width == 0 || self.height == 0 {
            return;
        }
        remember_frame(&canonical_pixels(self), self.width, self.height, self.reference.borrow().clone());
    }

    /// The first pixel whose colour differs from `want(x, y)`, as a message. The surface is the
    /// case's judged frame from here on.
    fn compare(&self, what: &str, want: impl Fn(usize, usize) -> Color) -> Result<(), String> {
        if PICTURES.load(Relaxed) {
            let mut reference=Vec::with_capacity(self.width*self.height*4);
            for y in 0..self.height {for x in 0..self.width {let p=want(x,y);reference.extend_from_slice(&[p.b,p.g,p.r,255]);}}
            *self.reference.borrow_mut()=Some(reference);
        }
        self.judge();
        for y in 0..self.height {
            for x in 0..self.width {
                let (got, w) = (self.color(x, y), want(x, y));
                if got != w {
                    return Err(format!("{what}: pixel ({x},{y}) is {} where the contract gives {}", hex(got), hex(w)));
                }
            }
        }
        self.sentinels()
    }
}

impl Drop for Guarded {
    /// A case that judges a single surface by reading its pixels, with no `compare` or `judge`,
    /// has that surface as its frame. Once a case has judged a surface explicitly, no dropped
    /// surface replaces it.
    fn drop(&mut self) {
        if !EXPLICIT_FRAME.load(Relaxed) && self.read.get() && PICTURES.load(Relaxed) && self.width > 0 && self.height > 0 {
            let mut pixels = Vec::with_capacity(self.width * self.height * 4);
            for y in 0..self.height {
                for x in 0..self.width {
                    let [r, g, b] = self.rgb(x, y);
                    pixels.extend_from_slice(&[b, g, r, 0xFF]);
                }
            }
            *LAST_JUDGED.lock().unwrap_or_else(|e| e.into_inner()) = Some((self.width, self.height, pixels, self.reference.borrow_mut().take()));
        }
        let _ = memory::munmap(self.map, self.map_len);
    }
}

/// A surface's pixels as canonical BGRX rows, X 0xFF, decoded by its channel order.
fn canonical_pixels(g: &Guarded) -> Vec<u8> {
    let mut pixels = Vec::with_capacity(g.width * g.height * 4);
    for y in 0..g.height {
        for x in 0..g.width {
            let [r, gr, b] = g.rgb(x, y);
            pixels.extend_from_slice(&[b, gr, r, 0xFF]);
        }
    }
    pixels
}

/// How many pixels differ from `bg`: the positive control that a drawing drew something.
fn drawn_pixels(g: &Guarded, bg: Color) -> usize {
    (0..g.height).flat_map(|y| (0..g.width).map(move |x| (x, y))).filter(|&(x, y)| g.color(x, y) != bg).count()
}

fn hex(c: Color) -> String {
    format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b)
}

const INK: Color = Color::rgb(200, 30, 90);
const PAPER: Color = Color::rgb(10, 20, 30);

fn in_rect(x: i64, y: i64, rx: i64, ry: i64, rw: i64, rh: i64) -> bool {
    rw > 0 && rh > 0 && x >= rx && x < rx + rw && y >= ry && y < ry + rh
}

/// A step result lifted into a case result, citing `section`.
fn step(section: &str, r: Result<(), String>) -> CaseResult {
    match r {
        Ok(()) => Ok(()),
        Err(msg) => at(section, msg),
    }
}

/// Cite a contract section on a step's error.
trait Cite<T> {
    fn cite(self, section: &str) -> Result<T, breenix_suite::suite::CaseError>;
}

impl<T, E: std::fmt::Display> Cite<T> for Result<T, E> {
    fn cite(self, section: &str) -> Result<T, breenix_suite::suite::CaseError> {
        self.map_err(|e| breenix_suite::suite::CaseError::Fail(format!("{e} ({CONTRACT} section {section})")))
    }
}

const WHITE: Color = Color::rgb(255, 255, 255);

/// A seeded xorshift generator, so a random scene is the same on every run.
struct Seeded(u64);

impl Seeded {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn range(&mut self, lo: i32, hi: i32) -> i32 {
        lo + (self.next() % (hi - lo + 1) as u64) as i32
    }
}

/// Where the guest reads the reviewed references (section 8.6).
const FRAMES: &str = "/usr/libexec/breenix/share/breengel/frames";

/// Require `g` to equal the reviewed reference `name` pixel for pixel. The reference is a
/// PNG decoded by libimg (section 13, certified by the png-decode cases); it must show
/// something, so a blank drawing cannot match a blank reference.
fn matches_reference(g: &Guarded, name: &str, section: &str) -> CaseResult {
    let path = format!("{FRAMES}/{name}");
    let bytes = std::fs::read(&path).map_err(|e| format!("cannot read the reviewed reference {path}: {e}")).cite(section)?;
    let img = libimg::png::decode(&bytes).map_err(|e| format!("the reviewed reference {path} does not decode: {e:?}")).cite(section)?;
    ensure((img.width as usize, img.height as usize) == (g.width, g.height), section, format!(
        "the reviewed reference {name} is {}x{}; the scene is {}x{}", img.width, img.height, g.width, g.height))?;
    let at_px = |x: usize, y: usize| {
        let p = &img.pixels[(y * g.width + x) * 4..][..4];
        Color::rgb(p[2], p[1], p[0])
    };
    let shown = (0..g.height).flat_map(|y| (0..g.width).map(move |x| (x, y))).filter(|&(x, y)| at_px(x, y) != Color::rgb(0, 0, 0)).count();
    ensure(shown > 0, section, format!("the reviewed reference {name} is blank"))?;
    let mut reference=img.pixels.clone();for p in reference.chunks_exact_mut(4){p[3]=255;}
    remember_frame(&canonical_pixels(g),g.width,g.height,Some(reference));
    for y in 0..g.height {
        for x in 0..g.width {
            if g.color(x, y) != at_px(x, y) {
                return at(section, format!("{name}: pixel ({x},{y}) is {} where the reviewed reference has {}", hex(g.color(x, y)), hex(at_px(x, y))));
            }
        }
    }
    step(section, g.sentinels())
}
