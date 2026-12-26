//! One's own templates: the pictures in the folder "Gus Kit Templates" of the user's home, each called as its file is. They
//! are drawings as File, Save writes them, so one that somebody puts there is a template too.
//!
//! The folder is read and the small pictures for the sheet (`super::sheet`) are made on a thread of their own, one after
//! another, and kept while the program runs, for the sheet to open at once however many there are. A file that is no
//! picture is passed over, and one that is damaged says so on its card.
use super::{file_io::{Completion, Over, Request}, no_replace::rename_no_replace, scene::Drawing, sheet::shrink, versions::{self, Publish, Seen, Stat}};
use breengel::job::Job;
use libbreenix::atomic_file::StdOperations;
use libbui::{widget::{button::Kind, dialog::Dialog}, Rect, Theme};
use libcollab::wire::Area;
use libgfx::blit::Texture;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};

pub use super::versions::TEMPLATES as FOLDER;
/// What the status line says once a template is saved, until the drawing changes.
pub const SAVED: &str = "Saved as a template";
/// The answers of this module's dialogs.
pub const CANCEL: u32 = 1;
pub const DO: u32 = 2;
/// The most letters of a name that somebody types.
const LETTERS: usize = 80;

/// What a template's card shows. A picture that was made is a PNG until the window has it.
pub enum Look { Waiting, Made(Vec<u8>), Drawn(Texture), Damaged }
pub struct Own {
    pub name: String,
    pub path: PathBuf,
    stat: Stat,
    /// The size that `look` was made for.
    size: (usize, usize),
    pub look: Look,
}
/// What the thread that reads the folder found.
enum News {
    Listed(Vec<(PathBuf, Stat)>),
    /// A picture as a PNG, or `None` for a damaged file.
    Drawn(PathBuf, Stat, Option<Vec<u8>>),
}
/// What the file worker does for this module, and not for the drawing that is open.
pub enum Errand {
    /// Read the template that a new drawing starts from.
    Open,
    /// Save this one as a template.
    Save(Drawing),
}

/// What the dialog over the sheet or the drawing asks.
pub enum Ask {
    /// The name of a new template.
    Name,
    /// Whether to replace the template that has the name.
    Replace(PathBuf, Seen, Drawing),
    Rename(PathBuf),
    /// Whether to delete the template whose card showed this file.
    Delete(PathBuf, Seen),
}

#[derive(Default)]
pub struct Shelf {
    /// Without one, as in most tests, there are none.
    folder: Option<PathBuf>,
    /// By name.
    pub all: Vec<Own>,
    /// The thread that reads the folder, what it finds, and the size that it makes the pictures in.
    reader: Option<(Job<()>, Receiver<News>)>,
    size: (usize, usize),
    /// Whether the folder has to be read again.
    stale: bool,
    pub errand: Option<Errand>,
    /// What the last one that was saved held.
    pub saved: [u8; 32],
    pub asking: Option<(Dialog, Ask)>,
    /// The template that is to be opened once the drawing here may go.
    pub wanted: Option<PathBuf>,
}
impl Shelf {
    pub fn new(folder: PathBuf) -> Self { Self { folder: Some(folder), ..Self::default() } }

    // ---- The sheet's pictures ----

    /// Look into the folder again: a file can have come from elsewhere.
    pub fn refresh(&mut self) { self.stale = true; }
    /// Take in what came from the folder, and have the pictures in the `size` that the sheet shows them in, if it is open.
    /// Returns whether what is there changed.
    pub fn fill(&mut self, size: Option<(usize, usize)>) -> bool {
        let changed = self.poll();
        let size = size.unwrap_or(self.size);
        if self.stale || self.size != size { (self.stale, self.size) = (false, size); self.read(); }
        changed
    }
    /// Whether pictures are still to come.
    pub fn working(&self) -> bool { self.reader.is_some() }
    fn read(&mut self) {
        let Some(folder) = self.folder.clone() else { return };
        let size = self.size;
        let known: Vec<(PathBuf, Stat)> = self.all.iter().filter(|own| own.size == size && !matches!(own.look, Look::Waiting)).map(|own| (own.path.clone(), own.stat)).collect();
        let (to, news) = channel();
        // Without a thread the sheet has the built-in ones, and the next time tries again.
        self.reader = Job::start("guskit-templates", move |_| { let _ = look(&folder, size, &known, &to); }).ok().map(|job| (job, news));
    }
    fn poll(&mut self) -> bool {
        let mut changed = false;
        while let Some((_, news)) = &self.reader {
            match news.try_recv() {
                Ok(News::Listed(files)) => {
                    let mut old = std::mem::take(&mut self.all);
                    self.all = files.into_iter().map(|(path, stat)| match old.iter().position(|own| own.path == path) {
                        // The picture stays until there is a new one, unless the file is another by now.
                        Some(i) if old[i].stat == stat => old.swap_remove(i),
                        _ => Own { name: name(&path), path, stat, size: (0, 0), look: Look::Waiting },
                    }).collect();
                }
                Ok(News::Drawn(path, stat, picture)) => {
                    let Some(own) = self.all.iter_mut().find(|own| own.path == path && own.stat == stat) else { continue };
                    (own.look, own.size) = (picture.map_or(Look::Damaged, Look::Made), self.size);
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => { self.reader = None; break; }
            }
            changed = true;
        }
        changed
    }

    /// Take the pictures that were made to the screen. Returns whether there was one.
    pub fn upload(&mut self) -> bool {
        let mut any = false;
        for own in &mut self.all {
            let Look::Made(png) = &own.look else { continue };
            own.look = libimg::Decoded::png(png).ok().and_then(|image| Texture::from_decoded(image).ok()).map_or(Look::Waiting, Look::Drawn);
            any = true;
        }
        any
    }

    // ---- What somebody does with them ----

    /// The file of the template at `i`, if it is one that opens.
    pub fn opens(&self, i: usize) -> Option<PathBuf> { self.all.get(i).filter(|own| !matches!(own.look, Look::Damaged)).map(|own| own.path.clone()) }

    /// Ask for the name of a new template; the drawing's own name is there to begin with.
    pub fn ask_name(&mut self, file: Option<&Path>, window: Rect, theme: &Theme) {
        let first = file.map(name).unwrap_or_default();
        let dialog = Dialog::new("Save as Template", "You find it under New from Template, and can start from it as often as you like.")
            .field("Name", &first, LETTERS).button(CANCEL, "Cancel", Kind::Cancel).button(DO, "Save", Kind::Default);
        self.asking = Some((dialog.open(window, theme), Ask::Name));
    }
    pub fn ask_rename(&mut self, i: usize, window: Rect, theme: &Theme) {
        let Some(own) = self.all.get(i) else { return };
        let dialog = Dialog::new("Rename Template", "What is it called from now on?").field("Name", &own.name, LETTERS).button(CANCEL, "Cancel", Kind::Cancel).button(DO, "Rename", Kind::Default);
        self.asking = Some((dialog.open(window, theme), Ask::Rename(own.path.clone())));
    }
    /// Return and Escape both keep it.
    pub fn ask_delete(&mut self, i: usize, window: Rect, theme: &Theme) {
        let Some(own) = self.all.get(i) else { return };
        let dialog = Dialog::new(&format!("Delete the template \u{201c}{}\u{201d}?", own.name), &format!("It goes to \u{201c}{}\u{201d}, where Open Version finds it.", versions::FOLDER))
            .button(DO, "Delete", Kind::Destructive).button(CANCEL, "Keep It", Kind::Default);
        self.asking = Some((dialog.open(window, theme), Ask::Delete(own.path.clone(), own.stat.seen())));
    }
    /// Take an answer of the dialog. Returns the save it leads to: of a drawing, or without one of the one that is open.
    pub fn answer(&mut self, choice: u32) -> Option<(PathBuf, Option<Drawing>, Over)> {
        use libbui::widget::dialog::replace;
        let (dialog, ask) = self.asking.take()?;
        let typed = dialog.text(0).to_owned();
        let no = |mut dialog: Dialog, ask: Ask, why: &str| { dialog.set_error(Some(why)); Some((dialog, ask)) };
        match (ask, choice) {
            (Ask::Replace(path, seen, drawing), replace::REPLACE) => return Some((path, Some(drawing), Over::Replace(seen))),
            (Ask::Replace(path, _, drawing), replace::KEEP_BOTH) => return Some((path, Some(drawing), Over::KeepBoth)),
            (ask @ (Ask::Name | Ask::Rename(_)), DO) if versions::file_name(&typed, ".png").is_none() => self.asking = no(dialog, ask, "Give it a name first."),
            (Ask::Name, DO) => {
                let path = self.folder.as_ref()?.join(versions::file_name(&typed, ".png")?);
                return Some((path, None, Over::Ask));
            }
            (Ask::Rename(path), DO) => {
                let ending = path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
                let to = path.with_file_name(versions::file_name(&typed, &ending)?);
                if to == path { return None; }
                match rename_no_replace(&path, &to) {
                    Ok(()) => {
                        if let Some(own) = self.all.iter_mut().find(|own| own.path == path) { (own.name, own.path) = (name(&to), to); }
                        self.all.sort_by_cached_key(|own| order(&own.path));
                        self.refresh();
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => self.asking = no(dialog, Ask::Rename(path), "Another template has this name."),
                    Err(e) => self.asking = no(dialog, Ask::Rename(path), &e.to_string()),
                }
            }
            (Ask::Delete(path, seen), DO) => {
                let mut publish = Publish::new(StdOperations, Some(seen.clone()), breengel::local_time::in_file_name(breengel::local_time::now()));
                match publish.move_old(&path) {
                    // Also when somebody was faster.
                    Ok(_) => self.all.retain(|own| own.path != path),
                    Err(e) => {
                        let why = if publish.taken { "Somebody has just saved another template with this name. Look at that one first.".into() } else { e.to_string() };
                        self.asking = no(dialog, Ask::Delete(path, seen), &why);
                    }
                }
                self.refresh();
            }
            _ => {}
        }
        None
    }
    /// A save found another template of that name: ask about it.
    pub fn ask_replace(&mut self, path: PathBuf, seen: Seen, drawing: Drawing, window: Rect, theme: &Theme) {
        self.asking = Some((Dialog::replace_existing(&name(&path)).open(window, theme), Ask::Replace(path, seen, drawing)));
    }
}

/// What a template is called: its file's name without the ending.
fn name(path: &Path) -> String { path.file_stem().unwrap_or_default().to_string_lossy().replace(char::is_control, "\u{fffd}") }
fn order(path: &Path) -> (String, PathBuf) { (name(path).to_lowercase(), path.into()) }

/// Say which templates the folder has, and then the pictures that are not `known`, until nobody wants them any more.
fn look(folder: &Path, size: (usize, usize), known: &[(PathBuf, Stat)], to: &Sender<News>) -> Option<()> {
    let mut files: Vec<(PathBuf, Stat)> = std::fs::read_dir(folder).into_iter().flatten().flatten().map(|entry| entry.path()).filter(|path| is_picture(path))
        .filter_map(|path| { let stat = Stat::of(&path).ok()?; Some((path, stat)) }).collect();
    files.sort_by_cached_key(|(path, _)| order(path));
    to.send(News::Listed(files.clone())).ok()?;
    // Nobody has opened the sheet yet.
    if size.0 == 0 { return None; }
    for (path, stat) in files.into_iter().filter(|file| !known.contains(file)) {
        // A file that nobody could foresee stops this card alone.
        let picture = std::panic::catch_unwind(|| small(&path, size)).ok().flatten();
        to.send(News::Drawn(path, stat, picture)).ok()?;
    }
    Some(())
}
/// Whether a file begins as a picture that Gus Kit opens.
fn is_picture(path: &Path) -> bool {
    use std::io::Read;
    let ending = path.extension().map(|e| e.to_string_lossy().to_lowercase());
    let hidden = path.file_name().is_some_and(|name| name.to_string_lossy().starts_with('.'));
    let begins: &[u8] = match ending.as_deref() { Some("png") => b"\x89PNG", Some("bmp") => b"BM", _ => return false };
    let mut head = vec![0; begins.len()];
    !hidden && path.is_file() && std::fs::File::open(path).and_then(|mut file| file.read_exact(&mut head)).is_ok() && head == begins
}
/// The picture in a file as large as it fits in that size, as a PNG.
fn small(path: &Path, (w, h): (usize, usize)) -> Option<Vec<u8>> {
    let Ok(Completion::Opened { image, .. }) = Request::Open(path.into()).run() else { return None };
    // Colored paper with nothing on it is as large as the card.
    let used = image.used().unwrap_or(Area::new(0, 0, w as i32, h as i32));
    // From so far off that a pixel of the card is the mean of a few.
    let far = (0..31).take_while(|far| used.w >> far >= 2 * w as i32 || used.h >> far >= 2 * h as i32).last().unwrap_or(0);
    let seen = Area::new(used.x >> far, used.y >> far, (used.w >> far).max(1), (used.h >> far).max(1));
    let from = (seen.w as usize, seen.h as usize);
    let size = if from.0 * h > from.1 * w { (w, (from.1 * w / from.0).max(1)) } else { ((from.0 * h / from.1).max(1), h) };
    shrink(&image.part_from(seen, far).still(), from, size)?.ok()
}
