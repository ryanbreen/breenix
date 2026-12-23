//! System Check: runs a catalog of checks on this computer, one at a time, and shows how each
//! ended (`bcheck/view.rs`). Without a desktop it prints the same results. It exits with 1 if
//! any check failed.
#[path = "bcheck/catalog.rs"]
mod catalog;
#[path = "bcheck/node.rs"]
mod node;
#[path = "bcheck/readback.rs"]
mod readback;
#[path = "bcheck/runner.rs"]
mod runner;
#[path = "bcheck/verdict.rs"]
mod verdict;
#[path = "bcheck/view.rs"]
mod view;

use std::time::{Duration, Instant};

use breengel::app::{run, App, AppError, Ui, UiEvent};
use breengel::tree::Tree;
use breengel::{Handled, Surface, Theme};
use libbui::shortcut::types_text;
use libbui::Key;
use runner::Runner;
use verdict::Verdict;
use view::{Check, Status, View};

/// How often a running check is looked at.
const LOOK: Duration = Duration::from_millis(50);
/// The timer a held press on the scroll bar's track scrolls on by.
const SCROLL: u64 = 1;

struct SystemCheck {
    view: View,
    active: Option<(usize, Runner, Instant)>,
    /// The user asked to close: the running check is stopped, and no other starts.
    closing: bool,
    /// Whether the drawn scroll bar has been read back.
    read_back: bool,
}

impl SystemCheck {
    /// See to the running check, and start the next. Whether the window changed.
    fn step(&mut self, ui: &mut Ui) -> bool {
        let mut changed = false;
        if let Some((index, runner, start)) = &mut self.active {
            let Some(verdict) = runner.poll() else { return false };
            finish(&mut self.view.checks[*index], verdict, *start);
            self.active = None;
            changed = true;
        }
        if self.closing {
            ui.quit();
            return changed;
        }
        match self.view.checks.iter().position(|check| check.status == Status::Waiting) {
            Some(index) => {
                let (check, start) = (&mut self.view.checks[index], Instant::now());
                match Runner::start(&check.argv, Duration::from_millis(check.deadline_ms)) {
                    Ok(runner) => {
                        check.status = Status::Running { pid: runner.pid() };
                        self.active = Some((index, runner, start));
                    }
                    Err(verdict) => finish(check, verdict, start),
                }
                changed = true;
            }
            None => ui.poll_every(None),
        }
        changed
    }

    /// Stop the running check and wait until it is gone.
    fn stop(&mut self) {
        if let Some((_, mut runner, _)) = self.active.take() {
            runner.cancel();
            while runner.poll().is_none() {
                std::thread::sleep(LOOK);
            }
        }
    }
}

impl App for SystemCheck {
    fn event(&mut self, event: &UiEvent<'_>, ui: &mut Ui) -> Handled {
        let changed = match event {
            UiEvent::Layout => {
                self.view.layout(ui.size());
                ui.poll_every(Some(LOOK));
                true
            }
            UiEvent::Poll => {
                if !std::mem::replace(&mut self.read_back, true) {
                    let capture = |pixels: &mut [u8]| libbreenix::window::capture(ui.window(), pixels, None).map(|_| ());
                    if let Some(line) = readback::scroll_bar(&self.view, ui.size(), ui.scale() as i32, capture) {
                        println!("[bcheck] {line}");
                    }
                }
                self.step(ui)
            }
            UiEvent::Pointer(input) => self.view.pointer(input),
            UiEvent::Timer { id: SCROLL, .. } => self.view.tick(ui.now_ms()),
            UiEvent::Wheel { dx, dy } => self.view.wheel(*dx, *dy),
            UiEvent::Key(key) if key.key == Key::Escape || (types_text(key) && matches!(key.text, "q" | "Q")) => {
                if self.close() {
                    ui.quit();
                }
                false
            }
            UiEvent::Key(key) => self.view.key(key),
            _ => false,
        };
        if let Some(delay_ms) = self.view.wake() {
            ui.timer(SCROLL, delay_ms, 0);
        }
        if changed { Handled::Redraw } else { Handled::NoChange }
    }
    fn draw(&mut self, fb: &mut Surface, theme: &Theme) {
        self.view.draw(fb, theme);
    }
    fn tree(&self) -> Tree {
        self.view.tree()
    }
    /// A running check is stopped first, and the window closes when it is gone.
    fn close(&mut self) -> bool {
        self.closing = true;
        if let Some((_, runner, _)) = &mut self.active {
            runner.cancel();
        }
        self.active.is_none()
    }
}


fn finish(check: &mut Check, verdict: Verdict, start: Instant) {
    check.status = if verdict.failed() { Status::Failed } else { Status::Passed };
    check.verdict = match verdict {
        Verdict::Pass => "pass".into(),
        Verdict::Exit(code) => format!("exit {code}"),
        Verdict::Signal(_, name) => name.into(),
        Verdict::ExecFailed(error) => format!("exec failed: {error}"),
        Verdict::TimedOut => "timed out".into(),
        Verdict::Cancelled => "cancelled".into(),
    };
    check.elapsed_ms = start.elapsed().as_millis() as u64;
}

fn run_headless(checks: &mut [Check]) {
    for check in checks.iter_mut().filter(|check| check.status == Status::Waiting) {
        let start = Instant::now();
        let verdict = match Runner::start(&check.argv, Duration::from_millis(check.deadline_ms)) {
            Err(verdict) => verdict,
            Ok(mut runner) => loop {
                if let Some(verdict) = runner.poll() {
                    break verdict;
                }
                std::thread::sleep(LOOK);
            },
        };
        finish(check, verdict, start);
        println!("[bcheck] {}: {}", check.name, check.verdict);
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let path = match args.as_slice() {
        [_] => "/usr/share/bcheck/catalog",
        [_, flag, path] if flag == "--catalog" => path,
        _ => {
            eprintln!("usage: bcheck [--catalog FILE]");
            std::process::exit(1);
        }
    };
    let catalog = std::fs::read_to_string(path).unwrap_or_else(|e| {
        eprintln!("[bcheck] {path}: {e}");
        std::process::exit(1)
    });
    let mut app = SystemCheck { view: View::new(view::checks(&catalog)), active: None, closing: false, read_back: false };
    match run("Self-Check", (view::WIDTH, view::HEIGHT), &mut app) {
        Ok(()) => {}
        Err(AppError::Open(_)) => run_headless(&mut app.view.checks),
        Err(e) => {
            eprintln!("[bcheck] {e}");
            app.stop();
            std::process::exit(1);
        }
    }
    std::process::exit(app.view.checks.iter().any(|check| check.status == Status::Failed).into());
}
