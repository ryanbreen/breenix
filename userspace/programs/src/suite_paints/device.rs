//! What the kernel does with paints that a program has no say in.

use std::time::{Duration, Instant};

use breengel_system::gpu::{self, abi};
use breenix_suite::suite::{fail, value, CaseError, CaseResult};
use libbreenix::process::{self, ForkResult};
use libbreenix::signal::{self, SIGKILL};
use libgfx::matrix::Matrix;
use libgfx::paint::{self, blend, Area, Corners, Filter, Rgba, Style};
use libgfx::surface::{Format, Rect, Surface};

use crate::{costs, streams};

/// What a device may be off by: a step, where its floats are rounded another way, and one pixel in a thousand where that
/// puts a place on the other side of an edge.
pub const NEAR: i128 = 1;
pub const FEW: usize = 10;

pub fn check(words: &[u32], world: &streams::World) -> Result<(), abi::stream::Refusal> {
    abi::stream::validate_paints(words, world).map(drop)
}

pub fn strangers() -> CaseResult {
    println!("{}", streams::strangers(streams::Strangers { count: 1_500, seed: 1, group: 1, near: NEAR, few: FEW, check }));
    Ok(())
}

/// The contexts and the resources that programs hold, and the bytes of them.
fn held() -> Result<[u64; 3], CaseError> {
    let text = std::fs::read_to_string("/proc/trace/counters").map_err(|e| format!("/proc/trace/counters: {e}"))?;
    let counter = |name: &str| {
        let value = text.lines().find_map(|line| line.split_once(':').filter(|(key, _)| key.trim() == name));
        value.and_then(|(_, rest)| rest.split_whitespace().next()?.parse().ok()).ok_or_else(|| format!("no counter {name}"))
    };
    Ok([counter("gpu_contexts")?, counter("gpu_resources")?, counter("gpu_resource_bytes")?])
}

/// Groups in groups, each with a blur, a blend mode, and a clip.
fn busy(s: &mut Surface, depth: u32) {
    let (w, h) = (s.width() as f32, s.height() as f32);
    s.push_round_clip(Area::new(3.0, 3.0, w - 6.0, h - 6.0), Corners::round(20.0));
    paint::fill(s, Area::new(10.5, 10.5, w / 2.0, h / 2.0), Corners::round(9.0), Rgba::new(250, 60, 20, 200), Style { opacity: 200, blend: blend::MULTIPLY });
    if depth > 0 {
        let bounds = Rect { x: 0, y: 0, w: w as i32, h: h as i32 };
        s.group(bounds, Style { opacity: 240, blend: blend::NORMAL }, &[Filter::Blur(7.0)], |s| busy(s, depth - 1));
    }
    s.pop_clip();
}

/// Run `f` in another process, which is killed after `after`, or may end before that.
fn elsewhere(after: Option<Duration>, f: impl FnOnce()) -> Result<(), CaseError> {
    match process::fork().map_err(|e| format!("fork: {e:?}"))? {
        ForkResult::Child => {
            f();
            process::exit(0)
        }
        ForkResult::Parent(pid) => {
            let pid = pid.raw() as i32;
            if let Some(after) = after {
                std::thread::sleep(after);
                signal::kill(pid, SIGKILL).map_err(|e| format!("kill: {e:?}"))?;
            }
            let mut status = 0;
            process::waitpid(pid, &mut status, 0).map_err(|e| format!("waitpid: {e:?}"))?;
            let as_asked = if after.is_some() { process::wifsignaled(status) } else { process::wifexited(status) && process::wexitstatus(status) == 0 };
            if as_asked { Ok(()) } else { Err(format!("the other program ended with status {status:#x}").into()) }
        }
    }
}

pub fn killed() -> CaseResult {
    let before = held()?;
    for after in [20, 90, 170, 260, 410, 700] {
        elsewhere(Some(Duration::from_millis(after)), || loop {
            let mut s = Surface::new(900, 700, Format::BGRA_PREMULTIPLIED).expect("a surface");
            s.batch(|s| busy(s, 6));
        })?;
        let began = Instant::now();
        while held()? != before {
            if began.elapsed() > Duration::from_secs(1) {
                return fail(format!("killed after {after} ms, a program left {:?}, where {before:?} were", held()?));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    // The device goes on.
    crate::paints::PAINT.iter().find(|case| case.id == "groups").map_or_else(|| fail("no case for groups"), |case| (case.run)())
}

pub fn nothing_old() -> CaseResult {
    let side = 700;
    elsewhere(None, || {
        let many: Vec<Surface> = (0..12).map(|_| {
            let mut s = Surface::new(side, side, Format::BGRA_PREMULTIPLIED).expect("a surface");
            paint::fill(&mut s, Area::new(0.0, 0.0, side as f32, side as f32), Corners::SQUARE, Rgba::new(255, 255, 255, 255), Style::PLAIN);
            s.batch(|s| busy(s, 3));
            s.wait().expect("the other program's picture");
            s
        }).collect();
        drop(many);
    })?;
    let clear = |s: &Surface, what: &str| {
        let mut read = vec![0; 4 * side * side];
        s.read(&mut read, 4 * side).map_err(|e| format!("reading: {e}"))?;
        match read.iter().position(|&b| b != 0) {
            Some(at) => fail(format!("byte {} of the pixel {}, {} of {what} is {}, of a picture that nobody drew", at % 4, at / 4 % side, at / 4 / side, read[at])),
            None => Ok(()),
        }
    };
    // Targets that nothing was drawn on, as another one that takes their pixels sees them.
    let new: Vec<Surface> = (0..12).map(|_| Surface::new(side, side, Format::BGRA_PREMULTIPLIED)).collect::<Result<_, _>>().map_err(|e| format!("{e:?}"))?;
    let all = Rect { x: 0, y: 0, w: side as i32, h: side as i32 };
    for new in &new {
        let mut s = Surface::new(side, side, Format::BGRA_PREMULTIPLIED).map_err(|e| format!("{e:?}"))?;
        paint::fill(&mut s, Area::new(0.0, 0.0, side as f32, side as f32), Corners::SQUARE, Rgba::new(0, 0, 0, 255), Style::blend(blend::CUT));
        libgfx::blit::blit_over_parts(&mut s, new, &[(all, (0, 0))]);
        clear(&s, "a new target")?;
    }
    // A layer that nothing is drawn on, put down over black: whatever comes of it was there before. A mode that reads what
    // is below, and a blur, have copies and layers of their own.
    for (style, filters) in [(Style::PLAIN, vec![Filter::Blur(5.0)]), (Style { opacity: 255, blend: blend::PLUS }, vec![]), (Style::opacity(200), vec![Filter::Blur(30.0)])] {
        let mut s = Surface::new(side, side, Format::BGRA_PREMULTIPLIED).map_err(|e| format!("{e:?}"))?;
        s.batch(|s| {
            s.group(Rect { x: 0, y: 0, w: side as i32, h: side as i32 }, style, &filters, |s| {
                // So small that it is no pixel's.
                s.push_matrix(&Matrix::scale(1e-3, 1e-3));
                paint::fill(s, Area::new(0.0, 0.0, 1e-3, 1e-3), Corners::SQUARE, Rgba::new(255, 255, 255, 1), Style::PLAIN);
                s.pop_matrix();
            });
        });
        clear(&s, "a group with nothing in it")?;
    }
    Ok(())
}

pub fn limit() -> CaseResult {
    // 2 s is when the kernel gives a submission up (docs/gui/gpu.md section 1.4.1).
    let slowest = ["paint", "clip", "a picture of 8 x 8", "a blur of 33", "a color, by its"].map(|what| costs::costliest(2048, Some(what))).into_iter().max().unwrap_or_default();
    value("slowest", slowest.as_millis() as i64, "ms", Some((0, 1_000)));
    let counters = gpu::counters();
    if counters.device_errors != 0 { return fail(format!("{} device errors", counters.device_errors)); }
    Ok(())
}
