//! Pictures of a drawing for other programs, and the questions that work with files can end in: about another file at a
//! path, about a drawing larger than a picture can be, and about a damaged file.
//!
//! An export is no save. The drawing keeps its file, and stays unsaved if it was.
use super::{file_io::{drawing_beside, is_drawing, Look, Over, Picture, Request}, tabs::{self, YOURS}, travel::SHOW_ALL, versions, App, Dialog, Drawing, History, Kind, Rect, Sight, Theme};
use libbui::widget::{dialog::replace, file_picker::FileKind};
use std::path::{Path, PathBuf};

/// What the status line says after a save, until the drawing changes again.
pub const SAVED: &str = "Saved";
/// How a line begins that says so of a picture whose drawing got a file of its own.
const SAVED_AS: &str = "Saved as \u{201c}";
/// How a line begins that names the picture that was exported.
const EXPORTED: &str = "Exported \u{201c}";

pub fn is_saved(message: &str) -> bool { message == SAVED || message.starts_with(SAVED_AS) }
pub fn is_exported(message: &str) -> bool { message.starts_with(EXPORTED) }
fn name(path: &Path) -> String { super::group::plain(&path.file_name().unwrap_or_default().to_string_lossy()) }
/// What a save to `path` says of a drawing that was in the file `before`.
pub fn saved(before: Option<&Path>, path: &Path) -> String {
    match before.filter(|before| !is_drawing(before) && drawing_beside(before.to_path_buf()) == path) {
        Some(picture) => format!("{SAVED_AS}{}\u{201d}. \u{201c}{}\u{201d} stays as it was", name(path), name(picture)),
        None => SAVED.into(),
    }
}
pub fn exported(path: &Path, still: bool) -> String { format!("{EXPORTED}{}\u{201d}{}", name(path), if still { ", where slime and lava stand still" } else { "" }) }

/// What Open shows, and what Save As and Export write.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Picks { #[default] Open, Save, Export }
impl Picks {
    /// A name that ends as a picture's does gets the ending of a drawing: whoever saves wants to have the drawing, and
    /// never has to answer a question first.
    pub fn kinds(self) -> Vec<FileKind> {
        vec![match self {
            Self::Open => FileKind::new("Drawings and pictures", &["gus", "png", "bmp"]),
            Self::Save => FileKind::new("Gus Kit drawing", &["gus"]).in_place_of(&["png", "bmp"]),
            Self::Export => FileKind::new("PNG picture", &["png"]).in_place_of(&["gus", "bmp"]),
        }]
    }
    /// The name that is offered for the drawing in a file, or for one of that name without any.
    pub fn name(self, file: Option<&Path>, drawing: &str) -> PathBuf {
        let ending = if self == Self::Export { ".png" } else { ".gus" };
        let own = file.and_then(Path::file_name).map(|name| drawing_beside(name.into()));
        let name = own.or_else(|| versions::file_name(tabs::stem(drawing), ".gus").map(Into::into)).unwrap_or_else(|| "Untitled.gus".into());
        if ending == ".png" { name.with_extension("png") } else { name }
    }
}

pub enum About {
    /// Another file is there.
    Exists(PathBuf),
    /// The drawing is larger than the picture there can be, whose export does that about a file at its path.
    Large(PathBuf, Over),
    /// The file is damaged, and this is what can be read of it.
    Damaged(PathBuf, Drawing, Option<Look>),
}
pub struct Asking { pub dialog: Dialog, pub about: About }
impl Asking {
    pub const CANCEL: u32 = 0;
    pub const DO: u32 = 1;
    pub fn exists(path: PathBuf, window: Rect) -> Self {
        Self { dialog: Dialog::replace_existing(&path.file_name().unwrap_or_default().to_string_lossy()).open(window, Theme::active()), about: About::Exists(path) }
    }
    pub fn too_large(path: PathBuf, over: Over, (w, h): (i32, i32), window: Rect) -> Self {
        let grouped = |n: i32| { let mut text = n.to_string(); let mut at = text.len(); while at > 3 { at -= 3; text.insert(at, ','); } text };
        let text = format!("It is {} by {} pixels, more than other programs can open. Gus Kit can export a smaller picture with all of it. The drawing itself stays as large as it is.", grouped(w), grouped(h));
        Self::new("This drawing is too large for one picture", &text, "Export Smaller Picture", window, About::Large(path, over))
    }
    pub fn damaged(path: PathBuf, left: Drawing, look: Option<Look>, window: Rect) -> Self {
        let text = "Some of the drawing can still be read. You can open that as a new drawing. The file stays as it is.";
        Self::new(&format!("\u{201c}{}\u{201d} is damaged", name(&path)), text, "Open What Is Left", window, About::Damaged(path, left, look))
    }
    fn new(title: &str, text: &str, action: &str, window: Rect, about: About) -> Self {
        Self { dialog: Dialog::new(title, text).button(Self::CANCEL, "Cancel", Kind::Cancel).button(Self::DO, action, Kind::Default).open(window, Theme::active()), about }
    }
    /// What the window's tree calls the question.
    pub fn key(&self) -> &'static str { match self.about { About::Exists(_) => "replace", About::Large(..) => "too-large", About::Damaged(..) => "damaged" } }
}

impl App {
    pub fn answer_about(&mut self, about: About, choice: u32) {
        match (about, choice) {
            (About::Exists(path), replace::REPLACE) => self.replace(path, None),
            (About::Exists(path), replace::KEEP_BOTH) => self.save_named(path, Over::KeepBoth),
            (About::Large(path, over), Asking::DO) => self.export(path, over, Picture::Smaller),
            (About::Damaged(path, left, look), Asking::DO) => {
                if !self.new_page(true) { return; }
                let name = self.free_name(&format!("{} (what is left)", tabs::stem(&name(&path))));
                self.page_mut().name = name;
                self.history = History::new(left);
                match look { Some(look) => self.look_from(Sight { at: look.at, zoom: look.zoom }), None => { self.look_about(SHOW_ALL, (0, 0)); } }
                self.message = format!("This is what is left of the damaged file. {YOURS}");
            }
            _ => self.unnamed(),
        }
    }
    /// Write a picture of the drawing in front.
    pub fn export(&mut self, path: PathBuf, over: Over, picture: Picture) {
        self.request_file(Request::Export { path, image: self.whole().clone(), look: self.look_kept(), picture, over });
    }
}
