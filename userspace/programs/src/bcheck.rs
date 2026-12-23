//! Breenix Self-Check — windowed post-boot test runner.
//!
//! Forks and execs a curated suite of test binaries, displaying live
//! GPU-rendered progress bars and per-test pass/fail results in a
//! compositor window.

use breengel::{CachedFont, Window, Event, Handled};
#[path = "bcheck/layout.rs"] mod layout;
use layout::Layout;
use std::time::Duration;

#[path = "bcheck/catalog.rs"] mod catalog;
#[path = "bcheck/node.rs"] mod node;
#[path = "bcheck/pointer.rs"] mod pointer;
#[path = "bcheck/runner.rs"] mod runner;
#[path = "bcheck/verdict.rs"] mod verdict;
use runner::Runner;
use verdict::Verdict;
use libbreenix::time;

use libgfx::color::Color;
use libgfx::shapes;
use libgfx::surface::Surface;
use libgfx::ttf_font;

use libbui::text::{Runs, ScaledText};
use libbui::Rect;
use libbui::widget::progress::{Progress, ProgressBar};
use libbui::widget::scroll_bar::ScrollBar;
use libbui::widget::Widget;

// ---------------------------------------------------------------------------
// Test definitions
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum TestStatus { Pending, Running, Pass, Fail }

struct TestDef {
    name: String,
    category: String,
    argv: Vec<String>,
    deadline_ms: u64,
    status: TestStatus,
    verdict: String,
    pid: Option<u32>,
    elapsed_ms: u32,
}

fn make_tests(path: &str) -> Result<Vec<TestDef>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    Ok(catalog::parse(&text).into_iter().map(|entry| match entry {
        Ok(entry) => TestDef { name: entry.name, category: entry.category, argv: entry.argv,
            deadline_ms: entry.deadline_ms, status: TestStatus::Pending, verdict: String::new(), pid: None, elapsed_ms: 0 },
        Err(error) => TestDef { name: format!("line {}", error.line), category: "catalog".into(), argv: vec![],
            deadline_ms: 0, status: TestStatus::Fail, verdict: format!("invalid catalog: {}", error.reason), pid: None, elapsed_ms: 0 },
    }).collect())
}

fn verdict_text(verdict: &Verdict) -> String {
    match verdict {
        Verdict::Pass => "pass".into(), Verdict::Exit(code) => format!("exit {code}"),
        Verdict::Signal(_, name) => (*name).into(),
        Verdict::ExecFailed(error) => format!("exec failed: {error}"),
        Verdict::TimedOut => "timed out".into(), Verdict::Cancelled => "cancelled".into(),
    }
}

fn finish_test(test: &mut TestDef, verdict: Verdict, start: u64) {
    test.status = if verdict.failed() { TestStatus::Fail } else { TestStatus::Pass };
    test.verdict = verdict_text(&verdict);
    test.pid = None;
    test.elapsed_ms = clock_ms().saturating_sub(start) as u32;
}

// ---------------------------------------------------------------------------
// Time helpers
// ---------------------------------------------------------------------------

fn clock_ms() -> u64 {
    let ts = time::now_monotonic().unwrap_or_default();
    (ts.tv_sec as u64) * 1000 + (ts.tv_nsec as u64) / 1_000_000
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

const WIN_W: u32 = 500;
const WIN_H: u32 = 480;

/// Compute the total content height of the test list (for scroll clamping).
fn content_height(tests: &[TestDef], layout: &Layout) -> i32 {
    let mut y = 0i32;
    let mut last_cat = "";
    for test in tests.iter() {
        if test.category != last_cat {
            last_cat = &test.category;
            if y > 0 { y += layout.text.px(4); }
            y += layout.category_h;
        }
        y += layout.row_h;
    }
    y
}

/// The device width of `text` in `t`'s size.
fn measure_text(ttf: Option<&mut CachedFont>, text: &str, t: &ScaledText) -> i32 {
    match ttf {
        Some(font) => ttf_font::text_width(font, text, t.size),
        None => text.chars().count() as i32 * t.cell_w,
    }
}

struct Totals { total: u32, passed: u32, failed: u32, running: u32 }

impl Totals {
    fn of(tests: &[TestDef]) -> Self {
        let count = |status| tests.iter().filter(|t| t.status == status).count() as u32;
        Self { total: tests.len() as u32, passed: count(TestStatus::Pass), failed: count(TestStatus::Fail),
            running: count(TestStatus::Running) }
    }
    fn completed(&self) -> u32 { self.passed + self.failed }
}

/// The overall progress bar: libbui's, its segments in the check colours, and "done/total
/// (percent)" as its detail line.
fn progress_bar(tests: &[TestDef], layout: &Layout) -> ProgressBar {
    let t = Totals::of(tests);
    let colors = &libbui::Theme::active().check;
    let s = layout.text.scale.max(1) as i32;
    let rect = Rect::new(layout.content.x / s, layout.bar_y / s, layout.content.w / s, layout.bar_h / s);
    let pct = if t.total > 0 { t.completed() * 100 / t.total } else { 0 };
    let mut buf = [0u8; 32];
    let len = format_progress(&mut buf, t.completed(), t.total, pct);
    let mut bar = ProgressBar::new(rect).detail(core::str::from_utf8(&buf[..len]).unwrap_or(""));
    if t.total > 0 {
        let whole = t.total as f32;
        // A running test shows at least 4 units of the track.
        let running = if t.running > 0 { (t.running as f32 / whole).max(4.0 / rect.w.max(1) as f32) } else { 0.0 };
        bar.set(Progress::Segments(vec![
            (t.passed as f32 / whole, colors.bar_pass),
            (t.failed as f32 / whole, colors.bar_fail),
            (running, colors.bar_run),
        ]));
    }
    bar
}

fn render(fb: &mut Surface, tests: &[TestDef], scroll_offset: i32, ttf: &mut Option<CachedFont>, font_size: f32) {
    let w = fb.width() as i32;
    let h = fb.height() as i32;
    let layout = Layout::new(ttf.as_ref(), font_size, fb.ui_scale(), w, h);
    let px = |n| layout.text.px(n);
    let content = layout.content;
    let (margin, inner_w) = (content.x, content.w);
    let colors = &libbui::Theme::active().check;
    let (body, all) = (layout.text, [0, 0, w, h]);
    let mut text = Runs::default();

    // Background
    fb.clear(colors.back);

    // Title
    let title = "BREENIX SELF-CHECK";
    let title_w = measure_text(ttf.as_mut(), title, &layout.title);
    text.push(title, (w - title_w) / 2, content.y, &layout.title, colors.title, all);

    // Header line
    shapes::fill_rect(fb, margin, layout.bar_y - px(8), inner_w, px(1), colors.header_rule);

    // Overall progress: passed, failed, and running, with the figures below.
    let totals = Totals::of(tests);
    progress_bar(tests, &layout).draw(fb, libbui::Theme::active());

    // Visible area for test list
    let visible_top = layout.list_y;
    let visible_bottom = h - layout.footer_h;

    // Test list (offset by scroll)
    let mut y = layout.list_y - scroll_offset;
    let mut last_cat = "";

    for test in tests.iter() {
        // Category header
        if test.category != last_cat {
            last_cat = &test.category;
            let cat_label = match test.category.as_str() {
                "core" => "CORE",
                "fs"   => "FILESYSTEM",
                "ipc"  => "IPC",
                "proc" => "PROCESS",
                "sig"  => "SIGNALS",
                "net"  => "NETWORK",
                _      => "OTHER",
            };
            if y > layout.list_y - scroll_offset {
                y += px(4); // Extra spacing between categories
            }
            // Only draw if visible
            if y >= visible_top && y + layout.category_h <= visible_bottom {
                let cat_tw = measure_text(ttf.as_mut(), cat_label, &body);
                text.push(cat_label, margin, y, &body, colors.category, all);
                shapes::fill_rect(fb, margin + cat_tw + px(4), y + px(3),
                                  layout.list_w - cat_tw - px(4), px(1), colors.rule);
            }
            y += layout.category_h;
        }

        if y + layout.row_h > visible_bottom {
            break; // Past the bottom — stop iterating
        }

        // Only draw row if it's in the visible region
        if y >= visible_top {
            // Status icon
            let (icon, icon_color): (&str, Color) = match test.status {
                TestStatus::Pass    => ("OK", colors.pass),
                TestStatus::Fail    => ("!!", colors.fail),
                TestStatus::Running => (">>", colors.running),
                TestStatus::Pending => ("..", colors.pending),
            };
            text.push(icon, margin + px(2), y, &body, icon_color, all);

            // Test name
            let (name_x, label_x) = (margin + 3 * layout.text.cell_w + px(4), w / 2);
            let look = libbui::Theme::active();
            let name = libbui::text::fit(&test.name, (label_x - name_x) / px(1) - look.space.m, look.text.body, look);
            text.push(name.as_ref(), name_x, y, &body, colors.text, all);

            // Status label
            let (label, label_color): (&str, Color) = match test.status {
                TestStatus::Pass    => (test.verdict.as_str(), colors.pass),
                TestStatus::Fail    => (test.verdict.as_str(), colors.fail),
                TestStatus::Running => ("RUN ", colors.running),
                TestStatus::Pending => ("    ", colors.pending),
            };
            text.push(label, label_x, y, &body, label_color, all);


        }

        y += layout.row_h;
    }

    // Footer
    let footer_y = h - layout.footer_h + px(4);
    shapes::fill_rect(fb, margin, footer_y - px(6), inner_w, px(1), colors.header_rule);

    let mut footer_buf = [0u8; 48];
    let footer_len = format_footer(&mut footer_buf, totals.passed, totals.failed, totals.total - totals.completed());
    let footer_str = core::str::from_utf8(&footer_buf[..footer_len]).unwrap_or("");
    text.push(footer_str, margin, footer_y, &body, colors.text, all);
    text.draw(fb, ttf.as_mut());
}

// ---------------------------------------------------------------------------
// Formatting helpers (no alloc)
// ---------------------------------------------------------------------------

fn format_u32(buf: &mut [u8], mut n: u32) -> usize {
    if n == 0 {
        buf[0] = b'0';
        return 1;
    }
    let mut tmp = [0u8; 10];
    let mut len = 0;
    while n > 0 {
        tmp[len] = b'0' + (n % 10) as u8;
        n /= 10;
        len += 1;
    }
    for i in 0..len {
        buf[i] = tmp[len - 1 - i];
    }
    len
}

fn format_progress(buf: &mut [u8], done: u32, total: u32, pct: u32) -> usize {
    let mut i = 0;
    i += format_u32(&mut buf[i..], done);
    buf[i] = b'/'; i += 1;
    i += format_u32(&mut buf[i..], total);
    buf[i] = b' '; i += 1;
    buf[i] = b'('; i += 1;
    i += format_u32(&mut buf[i..], pct);
    buf[i] = b'%'; i += 1;
    buf[i] = b')'; i += 1;
    i
}

fn format_footer(buf: &mut [u8], passed: u32, failed: u32, pending: u32) -> usize {
    let mut i = 0;
    // "PASS: N  FAIL: N  PEND: N"
    for &b in b"PASS: " { buf[i] = b; i += 1; }
    i += format_u32(&mut buf[i..], passed);
    for &b in b"  FAIL: " { buf[i] = b; i += 1; }
    i += format_u32(&mut buf[i..], failed);
    for &b in b"  PEND: " { buf[i] = b; i += 1; }
    i += format_u32(&mut buf[i..], pending);
    i
}

fn publish_tree(win: &mut Window, tests: &[TestDef], offset: i32, bar: &ProgressBar, scale: u32) {
    use breengel::tree::{Flag, Node, Role, Tree};
    let rows: Vec<_> = tests.iter().map(|test| node::Row { name: &test.name, state: match test.status {
        TestStatus::Pending => node::State::Pending,
        TestStatus::Running => node::State::Running { pid: test.pid.expect("running child") },
        TestStatus::Pass | TestStatus::Fail => node::State::Done { verdict: &test.verdict, failed: test.status == TestStatus::Fail },
    }}).collect();
    let bounds = [0, 0, i64::from(win.width()), i64::from(win.height())];
    let flags = vec![Flag::Enabled, Flag::Visible];
    // The bar's bounds are logical; the tree's are the window's device pixels.
    let s = scale.max(1) as i32;
    let mut progress = bar.tree_node("progress", Some("rows"), Rect::new(0, 0, win.width() as i32 / s, win.height() as i32 / s));
    for v in progress.bounds.iter_mut().chain(progress.clip.iter_mut()) { *v *= i64::from(scale); }
    win.set_tree(Tree { root: Node { key: "rows".into(), parent: None, role: Role::List, name: "Rows".into(),
        value: node::rows(&rows, offset), bounds, clip: bounds, flags: flags.clone() }, children: vec![Node {
        key: "totals".into(), parent: Some("rows".into()), role: Role::Status, name: "Totals".into(),
        value: node::totals(&rows), bounds, clip: bounds, flags,
    }, progress] });
}

fn frame(win: &mut Window, tests: &[TestDef], offset: i32, ttf: &mut Option<CachedFont>, font_size: f32,
    scroll: Option<(&ScrollBar, &libbui::Theme)>) -> Result<(), libbreenix::error::Error> {
    let scale = win.surface()?.ui_scale();
    let layout = Layout::new(ttf.as_ref(), font_size, scale, win.width() as i32, win.height() as i32);
    publish_tree(win, tests, offset, &progress_bar(tests, &layout), scale);
    let fb = win.surface()?;
    render(fb, tests, offset, ttf, font_size);
    if let Some((bar, theme)) = scroll { bar.draw(fb, theme); }
    win.present()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let path = match args.as_slice() {
        [_] => "/usr/share/bcheck/catalog",
        [_, flag, path] if flag == "--catalog" => path,
        _ => { eprintln!("usage: bcheck [--catalog FILE]"); std::process::exit(1); }
    };
    let mut tests = make_tests(path).unwrap_or_else(|error| { eprintln!("[bcheck] {error}"); std::process::exit(1) });
    let mut win = match Window::new(b"Self-Check", WIN_W, WIN_H) {
        Ok(win) => win,
        Err(_) => { run_headless(&mut tests); std::process::exit(exit_code(&tests)); }
    };
    let mut ttf_font = win.take_display_font();
    let body = libbui::Theme::active().text.body;
    let mut font_size = libbui::text::em(body);
    let ui_scale = win.surface().expect("self-check surface").ui_scale() as i32;
    if ui_scale != 1 { win.apply_resize(WIN_W * ui_scale as u32, WIN_H * ui_scale as u32).expect("scaled self-check"); }
    let layout = Layout::new(ttf_font.as_ref(), font_size, ui_scale as u32, win.width() as i32, win.height() as i32);
    let visible_h = layout.visible_h() / ui_scale;
    let total_h = content_height(&tests, &layout) / ui_scale;
    let r = layout.scroll_rect();
    let bar_rect = Rect::new(r[0] / ui_scale, r[1] / ui_scale, r[2] / ui_scale, r[3] / ui_scale);
    let mut scroll_bar = ScrollBar::new(bar_rect, total_h, visible_h);
    let theme = *libbui::Theme::active();
    // Present the scrollbar as soon as results become scrollable.
    if scroll_bar.can_scroll() && frame(&mut win, &tests, 0, &mut ttf_font, font_size, Some((&scroll_bar, &theme))).is_ok() {
        let mut pixels = vec![0u8; win.width() as usize * win.height() as usize * 4];
        match libbreenix::window::capture(win.id(), &mut pixels, None) {
            Ok(_) => {
                let x = bar_rect.x * ui_scale;
                let y = bar_rect.y * ui_scale;
                let (track, thumb) = (theme.scroll_track, theme.scroll_thumb);
                let samples = [(x, y, [track.b, track.g, track.r]),
                    (x + 3 * ui_scale, y + 2 * ui_scale, [thumb.b, thumb.g, thumb.r])];
                let exact = samples.iter().all(|(x, y, want)| {
                    let at = (*y as usize * win.width() as usize + *x as usize) * 4;
                    pixels[at..at + 3] == *want
                });
                if exact {
                    println!("[bcheck] scrollbar read back: bounds={},{},{},{} window={}x{} scale={} 2 pixels exact",
                        x, y, bar_rect.w * ui_scale, bar_rect.h * ui_scale, win.width(), win.height(), ui_scale);
                } else {
                    println!("[bcheck] scrollbar layout FAILED: track or thumb differs");
                }
            }
            Err(e) => println!("[bcheck] scrollbar layout FAILED: capture {}", e),
        }
    }

    let mut active: Option<(usize, Runner, u64)> = None;
    let mut closing = false;
    let mut pointer = pointer::Pointer::default();
    let sleep = libbreenix::types::Timespec { tv_sec: 0, tv_nsec: 50_000_000 };
    loop {
        let mut resize = None;
        let mut font_changed = false;
        let count = win.dispatch(|delivered| {
            match delivered.event.clone().shortcuts_as_close() {
                Event::KeyPress { keycode, ascii, .. } => match keycode {
                    breengel::keys::UP => scroll_bar.scroll(1),
                    breengel::keys::DOWN => scroll_bar.scroll(-1),
                    breengel::keys::ESC => closing = true,
                    _ if ascii == b'q' || ascii == b'Q' => closing = true,
                    _ => {},
                },
                Event::Scroll { delta_y, .. } => scroll_bar.scroll(delta_y),
                Event::MouseMove { x, y } => {
                    scroll_bar.update(&pointer.moved(x, y, ui_scale, delivered.time_ns / 1_000_000));
                }
                Event::MouseButton { button: breengel::buttons::LEFT, pressed, x, y } => {
                    scroll_bar.update(&pointer.left(pressed, x, y, ui_scale, delivered.time_ns / 1_000_000));
                }
                Event::PointerCancel => { scroll_bar.update(&pointer.cancel(ui_scale, delivered.time_ns / 1_000_000)); }
                Event::CloseRequested => closing = true,
                Event::ResizeRequested { width, height } => resize = Some((width, height)),
                Event::FontChanged => font_changed = true,
                Event::Resized { width, height } => {
                    let layout = Layout::new(ttf_font.as_ref(), font_size, ui_scale as u32, width as i32, height as i32);
                    let r = layout.scroll_rect();
                    scroll_bar.set_rect(Rect::new(r[0] / ui_scale, r[1] / ui_scale, r[2] / ui_scale, r[3] / ui_scale));
                    scroll_bar.set_dimensions(content_height(&tests, &layout) / ui_scale, layout.visible_h() / ui_scale);
                }
                _ => {}
            }
            Handled::Redraw
        }).unwrap_or_else(|error| { eprintln!("[bcheck] dispatch: {error}"); closing = true; 0 });
        if font_changed {
            win.put_display_font(ttf_font.take());
            ttf_font = win.take_display_font();
            font_size = libbui::text::em(body);
        }
        let resized = resize.is_some_and(|(width, height)| win.apply_resize(width, height).is_ok());
        if font_changed || resized {
            let layout = Layout::new(ttf_font.as_ref(), font_size, ui_scale as u32, win.width() as i32, win.height() as i32);
            let r = layout.scroll_rect();
            scroll_bar.set_rect(Rect::new(r[0] / ui_scale, r[1] / ui_scale, r[2] / ui_scale, r[3] / ui_scale));
            scroll_bar.set_dimensions(content_height(&tests, &layout) / ui_scale, layout.visible_h() / ui_scale);
        }
        let mut changed = count != 0;
        if closing { if let Some((_, runner, _)) = active.as_mut() { runner.cancel(); } }
        if let Some((index, runner, start)) = active.as_mut() {
            if let Some(verdict) = runner.poll() {
                finish_test(&mut tests[*index], verdict, *start);
                active = None;
                changed = true;
            }
        }
        if closing && active.is_none() { std::process::exit(exit_code(&tests)); }
        if !closing && active.is_none() {
            if let Some(index) = tests.iter().position(|test| test.status == TestStatus::Pending) {
                let start = clock_ms();
                match Runner::start(&tests[index].argv, Duration::from_millis(tests[index].deadline_ms)) {
                    Ok(runner) => { tests[index].status = TestStatus::Running; tests[index].pid = Some(runner.pid()); active = Some((index, runner, start)); }
                    Err(verdict) => finish_test(&mut tests[index], verdict, start),
                }
                changed = true;
            }
        }
        if changed { let _ = frame(&mut win, &tests, scroll_bar.offset() * ui_scale, &mut ttf_font, font_size, Some((&scroll_bar, &theme))); }
        else { let _ = time::nanosleep(&sleep); }
    }
}

fn exit_code(tests: &[TestDef]) -> i32 { i32::from(tests.iter().any(|test| test.status == TestStatus::Fail)) }

fn run_headless(tests: &mut [TestDef]) {
    for test in tests {
        if test.status != TestStatus::Pending { continue; }
        let start = clock_ms();
        let verdict = match Runner::start(&test.argv, Duration::from_millis(test.deadline_ms)) {
            Err(verdict) => verdict,
            Ok(mut runner) => loop {
                if let Some(verdict) = runner.poll() { break verdict; }
                std::thread::sleep(Duration::from_millis(50));
            },
        };
        finish_test(test, verdict, start);
        println!("[bcheck] {}: {}", test.name, test.verdict);
    }
}
