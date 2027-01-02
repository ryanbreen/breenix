//! Font Picker: chooses the font and the size of fixed-width text (`mono.font` and `mono.size`
//! in the system's font settings) and of the interface (`display.font` and `display.size`). It
//! lists the TrueType fonts in /usr/share/fonts, or in the folder after `--fonts`.
//!
//! This file hands the window (`bfontpicker/view.rs`) to breengel's app runner, reads the fonts
//! in a job, and saves the settings.
#[path = "bfontpicker/conf.rs"]
mod conf;
#[path = "bfontpicker/meta.rs"]
mod meta;
#[path = "bfontpicker/node.rs"]
mod node;
#[path = "bfontpicker/save.rs"]
mod save;
#[path = "bfontpicker/view.rs"]
mod view;

use std::path::{Path, PathBuf};

use breengel::app::{run, App, AppError, Ui, UiEvent};
use breengel::job::{Job, Worker, LOOK};
use breengel::tree::Tree;
use breengel::{FontConfig, Handled, Surface, Theme};
use libbui::widget::status_line::StatusKind;
use libbui::Key;
use libgfx::ttf_font::Font;
use save::SaveState;
use view::{shown, Action, Entry, Setting, View};

const FONT_DIR: &str = "/usr/share/fonts";

/// The timer a held press on the preview's scroll bar scrolls on by, and the one that ends a
/// status message.
const SCROLL: u64 = 1;
const STATUS: u64 = 2;

/// The names that the files of a family have for its bold and italic letters.
const STYLES: [&str; 5] = ["-Bold", "-Italic", "-BoldItalic", "-Oblique", "-BoldOblique"];

/// Whether `path` holds the bold or italic letters of a family whose plain ones are in `files` too: who chooses a
/// family has those with it.
fn is_style(path: &Path, files: &[PathBuf]) -> bool {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let Some(family) = STYLES.iter().find_map(|style| stem.strip_suffix(style)) else { return false };
    ["", "-Regular"].iter().any(|plain| files.contains(&path.with_file_name(format!("{family}{plain}.ttf"))))
}

/// The fonts in `dir` that a person can choose. A file that is not a usable font is an entry that says why.
fn scan(dir: &str, worker: &Worker) -> std::io::Result<Vec<Entry>> {
    let mut files = Vec::new();
    for file in std::fs::read_dir(dir)? {
        let path = file?.path();
        if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("ttf")) {
            files.push(path);
        }
    }
    let mut fonts = Vec::new();
    let chosen: Vec<_> = files.iter().filter(|path| !is_style(path, &files)).collect();
    for (done, path) in chosen.iter().enumerate() {
        if worker.cancelled() {
            break;
        }
        worker.progress(done, chosen.len());
        // A font of pictures has no letters to show.
        fonts.extend(Some(read(path)).filter(|entry| entry.font.as_ref().map_or(true, |font| font.glyph_index('a') != 0)));
    }
    Ok(fonts)
}

fn read(path: &Path) -> Entry {
    let read = std::fs::read(path).map_err(|e| e.to_string()).and_then(|data| {
        let mono = meta::is_mono(&data).map_err(str::to_string)?;
        Ok((mono, Font::parse(&data).map_err(|e| format!("{e:?}"))?))
    });
    let (mono, font) = match read {
        Ok((mono, font)) => (mono, Ok(font)),
        Err(why) => (false, Err(why)),
    };
    let name = path.file_stem().unwrap_or_default().to_string_lossy().replace(['-', '_'], " ");
    Entry { path: path.to_string_lossy().into_owned(), name, mono, font }
}

struct FontPicker {
    view: View,
    dir: String,
    scan: Option<Job<std::io::Result<Vec<Entry>>>>,
    state: SaveState,
}

impl FontPicker {
    /// Start reading the fonts.
    fn start(&mut self) {
        let dir = self.dir.clone();
        match Job::start("font-scan", move |worker| scan(&dir, worker)) {
            Ok(job) => self.scan = Some(job),
            Err(e) => self.view.set_fonts(Vec::new(), format!("The fonts could not be read: {e}")),
        }
    }

    /// See how far the reading is. Whether the window changed.
    fn look(&mut self) -> bool {
        let Some(job) = &mut self.scan else { return false };
        let Some(read) = job.poll() else {
            return job.progress().is_some_and(|(done, total)| self.view.reading(done, total));
        };
        self.scan = None;
        match read {
            Ok(Ok(fonts)) => self.view.set_fonts(fonts, format!("There are no fonts in {}", self.dir)),
            Ok(Err(e)) => self.view.set_fonts(Vec::new(), format!("{} could not be read: {e}", self.dir)),
            Err(_) => self.view.set_fonts(Vec::new(), "Reading the fonts failed".into()),
        }
        true
    }

    /// Save what the user asked for, and say how that went.
    fn act(&mut self, action: Action, now_ms: u64) {
        let (mono, done) = match action {
            Action::Use(i) => {
                let font = &self.view.fonts[i];
                if let Err(why) = &font.font {
                    self.state.save = Some("failed");
                    self.state.error = Some(why.clone());
                    return self.view.status.show(StatusKind::Error, format!("{} cannot be used: {why}", font.name), now_ms);
                }
                if self.state.update(if font.mono { "mono.font" } else { "display.font" }, &font.path) {
                    let setting = if font.mono { &mut self.view.mono } else { &mut self.view.display };
                    setting.path = font.path.clone();
                }
                (font.mono, format!("now uses {}", font.name))
            }
            Action::Resize { mono, size } => {
                if self.state.update(if mono { "mono.size" } else { "display.size" }, &format!("{size:.1}")) {
                    let setting = if mono { &mut self.view.mono } else { &mut self.view.display };
                    setting.size = size;
                }
                (mono, format!("is now size {}", shown(size)))
            }
        };
        match self.state.save {
            Some("saved") => {
                let text = if mono { "Fixed-width text" } else { "Interface text" };
                self.view.status.show(StatusKind::Success, format!("{text} {done}"), now_ms);
            }
            Some("failed") => self.view.status.show(StatusKind::Error, format!("Couldn\u{2019}t save: {}", self.state.message()), now_ms),
            _ => self.view.status.show(StatusKind::Error, self.state.message(), now_ms),
        }
        self.view.refresh();
    }
}

impl App for FontPicker {
    fn event(&mut self, event: &UiEvent<'_>, ui: &mut Ui) -> Handled {
        let changed = match event {
            UiEvent::Layout => {
                self.view.layout(ui.size());
                true
            }
            UiEvent::Poll => self.look(),
            UiEvent::Pointer(input) => self.view.pointer(input),
            UiEvent::Wheel { dx, dy } => self.view.wheel(ui.pointer().0, *dx, *dy),
            UiEvent::Timer { id: SCROLL, .. } => self.view.tick(ui.now_ms()),
            UiEvent::Timer { id: STATUS, .. } => self.view.status.tick(ui.now_ms()),
            UiEvent::Key(key) if key.key == Key::Escape => {
                ui.quit();
                false
            }
            UiEvent::Key(key) => self.view.key(key, ui.now_ms()),
            _ => false,
        };
        let action = self.view.take_action();
        let acted = action.is_some();
        if let Some(action) = action {
            self.act(action, ui.now_ms());
        }
        ui.poll_every(self.scan.as_ref().map(|_| LOOK));
        if let Some(delay_ms) = self.view.wake() {
            ui.timer(SCROLL, delay_ms, 0);
        }
        if let Some(delay_ms) = self.view.status.wake() {
            ui.timer(STATUS, delay_ms, 0);
        }
        if changed || acted { Handled::Redraw } else { Handled::NoChange }
    }
    fn draw(&mut self, fb: &mut Surface, theme: &Theme) {
        self.view.draw(fb, theme);
    }
    fn tree(&self) -> Tree {
        self.view.tree(self.state.save, self.state.error.as_deref())
    }
}

fn main() -> Result<(), AppError> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dir = match args.as_slice() {
        [] => FONT_DIR,
        [flag, dir] if flag == "--fonts" => dir,
        _ => {
            eprintln!("usage: bfontpicker [--fonts FOLDER]");
            std::process::exit(2);
        }
    };
    let path = std::env::var_os("BREENIX_CONFIG_ROOT").map_or_else(|| "/".into(), std::path::PathBuf::from).join("etc/fonts.conf");
    let mut state = SaveState { path, save: None, error: None };
    if let Err(e) = libbreenix::atomic_file::remove_stale(&state.path) {
        state.error = Some(e.to_string());
    }
    let read = std::fs::read_to_string(&state.path).map_err(|e| e.to_string());
    let config = read.and_then(|text| FontConfig::parse(&text).map_err(|e| format!("{e:?}"))).unwrap_or_else(|e| {
        state.error = Some(e);
        FontConfig::default()
    });
    let mut view = View::new(
        Setting { path: config.mono_path, size: config.mono_size },
        Setting { path: config.display_path, size: config.display_size },
    );
    if let Some(error) = &state.error {
        view.status.show(StatusKind::Error, format!("The font settings could not be read: {error}"), 0);
    }
    let mut app = FontPicker { view, dir: dir.into(), scan: None, state };
    app.start();
    run("Font Picker", (view::WIDTH, view::HEIGHT), &mut app)
}
