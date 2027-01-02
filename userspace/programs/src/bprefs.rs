//! bprefs: Preferences, the desktop's settings app (docs/users/design.md,
//! "Preferences"). It runs as the user. A pane list on the left chooses the
//! pane on the right; each pane shows the live system state, read again after
//! a change, and a change that needs root goes through bprefs-helper with
//! the user's own password.
//!
//!   bprefs [--pane about|users|network|datetime]
//!
//! Keys: Tab and Shift+Tab move the focus, Up and Down choose a pane, an
//! account, or an interface, Enter presses the focused button or applies a
//! sheet, Space ticks a box, Escape closes a sheet, and Ctrl+Q quits.
#[path = "bprefs/about.rs"]
mod about;
#[path = "bprefs/app.rs"]
mod app;
#[path = "bprefs/datetime.rs"]
mod datetime;
#[path = "bprefs/helper_client.rs"]
mod helper_client;
#[path = "bprefs_helper/netconf.rs"]
mod netconf;
#[path = "bprefs/network.rs"]
mod network;
mod network_time;
#[path = "bprefs_helper/rules.rs"]
mod rules;
#[path = "bprefs_helper/timeconf.rs"]
mod timeconf;
#[path = "bprefs/view.rs"]
mod view;
#[path = "bprefs_helper/wire.rs"]
mod wire;
// The longest password the shared field takes is the longest the helper takes.
const _: () = assert!(libbui::secret_field::MAX_SECRET == wire::MAX_SECRET);

use app::{Loaded, Pane, Users};
use breengel::app::{run, App, AppError, Ui, UiEvent};
use breengel::tree::Tree;
use breengel::job::LOOK;
use breengel::Handled;
use helper_client::Pending;
use libbui::widget::status_line::StatusKind;
use libbui::Theme;
use libgfx::surface::Surface;
use std::time::{Duration, Instant};
use view::Prefs;

/// How often the Date & Time pane reads again, so its clock keeps time, and the Network pane
/// while the DHCP client works.
const FOLLOW: Duration = Duration::from_secs(1);
/// The timer a held press on a scroll bar's track scrolls on by, and the one that ends what
/// the foot says.
const SCROLL: u64 = 1;
const STATUS: u64 = 2;

fn display_mode() -> Result<(u32, u32, u32), String> {
    libbreenix::gpu::current_mode().map(|m| (m.width, m.height, m.scale)).map_err(|e| format!("display mode: {e}"))
}

fn loaded<T>(read: Result<T, String>) -> Loaded<T> {
    read.map_or_else(Loaded::Failed, Loaded::Ready)
}

fn load(uid: u32) -> (Loaded<about::About>, Loaded<Users>) {
    let read = |path: &str| std::fs::read(path).map_err(|e| format!("{path}: {e}"));
    let users = read("/etc/passwd").and_then(|passwd| Ok(Users::new(uid, passwd, read("/etc/group")?)));
    (loaded(about::read(display_mode())), loaded(users))
}

fn load_datetime() -> Loaded<datetime::DateTime> {
    match libbreenix::time::now_monotonic() {
        Ok(now) => loaded(datetime::read((now.as_nanos() / 1_000_000) as u64, breengel::local_time::session_zone().as_deref(), breengel::local_time::read_hours_24())),
        Err(e) => Loaded::Failed(format!("monotonic clock: {e:?}")),
    }
}

struct Preferences {
    prefs: Prefs,
    /// The change the helper is making.
    pending: Option<Pending>,
    /// When the panes' state was last read.
    read: Instant,
}

impl Preferences {
    fn reload(&mut self) {
        let app = &mut self.prefs.app;
        app.reload = false;
        let (about, users) = load(app.uid);
        app.replace(about, users);
        app.replace_network(loaded(network::read()));
        app.replace_datetime(load_datetime());
        self.read = Instant::now();
    }

    /// Start the change the sheet asked for. The helper gets the fields from the sheet's own
    /// buffers, and the secrets among them are then wiped.
    fn submit(&mut self, now_ms: u64) {
        let app = &mut self.prefs.app;
        app.submit = false;
        match app.run().map(|run| Pending::start(run.op, &run.fields)) {
            Some(Ok(running)) => {
                self.pending = Some(running);
                app.started();
            }
            Some(Err(e)) => self.finish(Err(e), now_ms),
            None => self.finish(Err("the request has the wrong fields".into()), now_ms),
        }
    }

    /// The change ended.
    fn finish(&mut self, result: Result<(), String>, now_ms: u64) {
        let (done, switched) = (result.is_ok(), self.prefs.app.switch.is_some());
        self.prefs.app.finished(result);
        if done {
            self.prefs.say(StatusKind::Success, now_ms);
        } else if switched {
            // A switch has no sheet to show why it did not turn.
            self.prefs.say(StatusKind::Error, now_ms);
        }
    }

    /// Whether the pane shows something that changes by itself.
    fn follows(&self) -> bool {
        let app = &self.prefs.app;
        app.pane == Pane::DateTime || app.network_working()
    }

    /// Look at the running change, and read again what changes by itself; whether either
    /// changed the window.
    fn poll(&mut self, now_ms: u64) -> bool {
        if let Some(result) = self.pending.as_mut().and_then(Pending::poll) {
            self.pending = None;
            self.finish(result, now_ms);
            return true;
        }
        if !self.follows() || self.read.elapsed() < FOLLOW {
            return false;
        }
        self.read = Instant::now();
        let app = &mut self.prefs.app;
        match app.pane {
            Pane::DateTime => app.replace_datetime(load_datetime()),
            _ => app.replace_network(loaded(network::read())),
        }
        true
    }
}

impl App for Preferences {
    fn event(&mut self, event: &UiEvent<'_>, ui: &mut Ui) -> Handled {
        let prefs = &mut self.prefs;
        let mut stale = false;
        let mut changed = match event {
            UiEvent::Layout => {
                // The desktop's appearance is among what a window is laid out for.
                prefs.app.light = !breengel::look::dark();
                stale = true;
                prefs.layout(ui.size());
                true
            }
            UiEvent::Pointer(input) => prefs.pointer(input),
            UiEvent::Wheel { dx, dy } => prefs.wheel(*dx, *dy),
            UiEvent::Key(key) => prefs.key(key),
            UiEvent::Timer { id: SCROLL, .. } => prefs.tick(ui.now_ms()),
            UiEvent::Timer { id: STATUS, .. } => prefs.status_tick(ui.now_ms()),
            UiEvent::Poll => {
                stale = self.poll(ui.now_ms());
                stale
            }
            _ => false,
        };
        if self.prefs.app.submit {
            self.submit(ui.now_ms());
            stale = true;
        }
        if self.prefs.app.reload {
            self.reload();
            stale = true;
        }
        if stale {
            self.prefs.refresh();
            changed = true;
        }
        if let Some(delay_ms) = self.prefs.wake() {
            ui.timer(SCROLL, delay_ms, 0);
        }
        if let Some(delay_ms) = self.prefs.status_wake() {
            ui.timer(STATUS, delay_ms, 0);
        }
        ui.poll_every(if self.pending.is_some() { Some(LOOK) } else { self.follows().then_some(FOLLOW) });
        if changed { Handled::Redraw } else { Handled::NoChange }
    }
    fn draw(&mut self, fb: &mut Surface, theme: &Theme) {
        self.prefs.draw(fb, theme);
    }
    fn tree(&self) -> Tree {
        self.prefs.tree()
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let mut pane = Pane::About;
    while let Some(arg) = args.next() {
        match (arg.as_str(), args.next().and_then(|name| Pane::from_key(&name))) {
            ("--pane", Some(named)) => pane = named,
            _ => {
                eprintln!("usage: bprefs [--pane about|users|network|datetime|appearance]");
                std::process::exit(2);
            }
        }
    }
    if let Err(e) = show(pane) {
        eprintln!("bprefs: {e}");
        std::process::exit(1);
    }
}

/// Run the window until it closes. A sheet left open is dropped on return, which wipes its
/// secrets.
fn show(pane: Pane) -> Result<(), AppError> {
    let uid = bu_sys::user_ids().0;
    let (about, users) = load(uid);
    let mut app = app::App::new(uid, pane, about, users);
    app.replace_network(loaded(network::read()));
    app.replace_datetime(load_datetime());
    app.zones = datetime::zones;
    let mut preferences = Preferences { prefs: Prefs::new(app), pending: None, read: Instant::now() };
    run("Preferences", view::WINDOW, &mut preferences)
}
