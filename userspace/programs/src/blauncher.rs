//! blauncher -- the quick launcher: a search field over the installed programs, on Breengel's
//! app runner. `blauncher/view.rs` holds what it shows and what its keys do.
//!
//! Controls:
//!   Type          Filter the programs (case-insensitive substring)
//!   Up/Down       Move the selection (Page Up/Page Down by a page)
//!   Wheel         Scroll the list
//!   Return        Open the selected program
//!   Escape        Dismiss
//!   Click         Select a row (a double-click opens it)
//!   Click outside Dismiss

#[path = "blauncher/catalog.rs"]
mod catalog;
#[path = "blauncher/launch.rs"]
mod launch;
#[path = "blauncher/layout.rs"]
mod layout;
#[path = "blauncher/node.rs"]
mod node;
#[path = "blauncher/view.rs"]
mod view;

use std::process;

use breengel::app::{run, App, Ui, UiEvent};
use breengel::tree::Tree;
use breengel::{Handled, Surface, Theme};
use libbreenix::{errno::Errno, error::Error};
use view::{Act, View};

struct Launcher {
    view: View,
}

impl App for Launcher {
    fn event(&mut self, event: &UiEvent<'_>, ui: &mut Ui) -> Handled {
        let act = match event {
            UiEvent::Layout => {
                self.view.font = (ui.display_path().into(), ui.display_size());
                self.view.layout(ui.size());
                Act::Redraw
            }
            UiEvent::WindowFocus(true) => {
                self.view.focused = true;
                Act::Redraw
            }
            // Clicked away from. It opens without the keyboard, which is no reason to go.
            UiEvent::WindowFocus(false) if self.view.focused => Act::Close,
            UiEvent::Key(key) => self.view.key(key),
            UiEvent::Pointer(input) => self.view.pointer(input),
            UiEvent::Wheel { dy, .. } => self.view.wheel(*dy),
            _ => Act::Nothing,
        };
        match act {
            Act::Nothing => return Handled::NoChange,
            Act::Redraw => {}
            Act::Close => ui.quit(),
            Act::Launch => match self.view.chosen().map(launch_app) {
                Some(Err(error)) => self.view.failed(error),
                Some(Ok(())) => ui.quit(),
                None => {}
            },
        }
        Handled::Redraw
    }
    fn draw(&mut self, fb: &mut Surface, theme: &Theme) {
        self.view.draw(fb, theme);
    }
    fn tree(&self) -> Tree {
        self.view.tree()
    }
}

/// Start `app`, or say why it did not start.
fn launch_app(app: &catalog::Entry) -> Result<(), String> {
    let started = start(app);
    if started.is_err() {
        // The launcher stays open: leave no zombie of a child that did not become the program.
        let mut status = 0;
        while matches!(libbreenix::process::waitpid(-1, &mut status, libbreenix::process::WNOHANG), Ok(pid) if pid.raw() != 0) {}
    }
    started
}

fn start(app: &catalog::Entry) -> Result<(), String> {
    if app.mode == catalog::Mode::Terminal {
        use std::os::unix::fs::PermissionsExt;
        let path = &app.argv[0];
        let metadata = std::fs::metadata(path).map_err(|error|
            launch::error_text(path, error.kind() == std::io::ErrorKind::NotFound, &error.to_string()))?;
        if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
            return Err(format!("Not executable: {path}"));
        }
        libbreenix::fs::access(path, libbreenix::fs::X_OK).map_err(|error|
            launch::error_text(path, matches!(error, Error::Os(Errno::ENOENT)), &error.to_string()))?;
    }
    let argv = if app.mode == catalog::Mode::Gui { launch::gui_argv(&app.argv) }
        else { launch::terminal_argv(&app.argv) };
    let strings: Vec<_> = argv.iter().map(|field| std::ffi::CString::new(field.as_bytes()))
        .collect::<Result<_, _>>().map_err(|error| error.to_string())?;
    let mut pointers: Vec<_> = strings.iter().map(|field| field.as_ptr().cast::<u8>()).collect();
    pointers.push(core::ptr::null());
    libbreenix::process::spawnv(strings[0].as_bytes_with_nul(), pointers.as_ptr())
        .map(|_| ())
        .map_err(|error| launch::error_text(&argv[0], matches!(error, Error::Os(Errno::ENOENT)), &error.to_string()))
}

fn main() {
    let mut args = std::env::args().skip(1);
    let path = match args.next().as_deref() {
        None => "/usr/share/applications/catalog".to_owned(),
        Some("--catalog") => args.next().unwrap_or_else(|| { eprintln!("--catalog requires a file"); process::exit(1) }),
        Some(_) => { eprintln!("usage: blauncher [--catalog FILE]"); process::exit(1) }
    };
    let contents = std::fs::read_to_string(&path).unwrap_or_else(|e| { eprintln!("{path}: {e}"); process::exit(1) });
    let (entries, errors) = catalog::parse(&contents);
    let screen_h = libbreenix::gpu::current_mode().map_or(800, |m| (m.height / m.scale.clamp(1, 2)) as i32);
    let size = layout::window(screen_h, errors.len());
    // The mark before the title asks bwm for a window with no frame, in the middle.
    if let Err(e) = run("\u{1}Launcher", size, &mut Launcher { view: View::new((entries, errors)) }) {
        eprintln!("[blauncher] {e}");
        process::exit(1);
    }
}
