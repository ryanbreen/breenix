//! Log Viewer: shows log files as they grow, one to a tab. Opens the files it is given, or
//! `/var/log/kernel.log`. `blog/screen.rs` draws it.
//!
//! Navigation:
//!   Up/k         Scroll up one line
//!   Down/j       Scroll down one line
//!   PgUp         Page up
//!   PgDn/Space   Page down
//!   g/Home       Go to top
//!   G/End        Go to bottom, enable follow
//!   f            Toggle follow mode
//!   /            Search; n and N go to the next match and the one before
//!   Tab          Next tab, and with Shift the one before; Control Tab does too, even in a search
//!   q            Quit
#[path = "blog/layout.rs"]
mod layout;
#[path = "blog/node.rs"]
mod node;
#[path = "blog/screen.rs"]
mod screen;
#[path = "blog/tail.rs"]
mod tail;
#[path = "blog/view.rs"]
mod view;

use std::fs::File;
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::time::Duration;

use breengel::app::{run, App, AppError, Ui, UiEvent};
use breengel::tree::Tree;
use breengel::{Handled, Surface, Theme};
use libbui::shortcut::types_text;
use screen::{Screen, Tab, HEIGHT, WIDTH};
use tail::Action;

/// How often the files are looked at: one that grows cannot send an event.
const LOOK: Duration = Duration::from_millis(500);

struct Log(Screen);

/// Take in what a tab's file has gained, or its new contents when it was cut short or
/// replaced. Whether the tab changed. A file that cannot be read keeps what was read before.
fn read_file(tab: &mut Tab) -> bool {
    let before = (tab.open, tab.tail.offset(), tab.error.take());
    let mut action = Action::Read;
    // Opening the path each time finds a file that log rotation renamed another over.
    let read = File::open(&tab.path).and_then(|mut file| {
        let meta = file.metadata()?;
        action = tab.tail.observe(meta.ino(), meta.len() as usize);
        tab.open = true;
        file.seek(SeekFrom::Start(tab.tail.offset() as u64))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        if !bytes.is_empty() {
            tab.tail.feed(&bytes);
        }
        Ok(())
    });
    // The window waits for a file that is not there, and says why it cannot read one that is.
    tab.error = read.err().filter(|e| e.kind() != ErrorKind::NotFound).map(|e| match e.kind() {
        ErrorKind::PermissionDenied => "You do not have permission to read it.".into(),
        _ => e.to_string(),
    });
    action != Action::Read || (tab.open, tab.tail.offset()) != (before.0, before.1) || tab.error != before.2
}

impl Log {
    /// Look at the tabs' files. Whether the window changed.
    fn read(&mut self) -> bool {
        let mut changed = false;
        for index in 0..self.0.tabs.len() {
            if read_file(&mut self.0.tabs[index]) {
                self.0.refresh(index);
                changed = true;
            }
        }
        changed
    }
}

impl App for Log {
    fn event(&mut self, event: &UiEvent<'_>, ui: &mut Ui) -> Handled {
        let changed = match event {
            UiEvent::Layout => {
                ui.poll_every(Some(LOOK));
                let mono = &mut self.0.mono;
                ui.put_mono_font(mono.font.take());
                mono.font = ui.take_mono_font();
                mono.size = ui.mono_size();
                mono.path = ui.mono_path().into();
                self.0.layout(ui.size(), ui.scale());
                true
            }
            UiEvent::Poll => self.read(),
            UiEvent::Pointer(input) => self.0.pointer(input),
            UiEvent::Wheel { dy, .. } => self.0.wheel(ui.pointer(), *dy),
            UiEvent::Key(key) if !self.0.searching() && types_text(key) && matches!(key.text, "q" | "Q") => {
                ui.quit();
                false
            }
            UiEvent::Key(key) => self.0.key(key),
            _ => false,
        };
        if changed { Handled::Redraw } else { Handled::NoChange }
    }
    fn draw(&mut self, fb: &mut Surface, theme: &Theme) {
        self.0.draw(fb, theme);
    }
    fn tree(&self) -> Tree {
        self.0.tree()
    }
}

fn main() -> Result<(), AppError> {
    let mut paths: Vec<String> = std::env::args().skip(1).collect();
    if paths.is_empty() {
        paths.push("/var/log/kernel.log".into());
    }
    let mut log = Log(Screen::new(paths));
    log.read();
    run("Log Viewer", (WIDTH, HEIGHT), &mut log)
}
