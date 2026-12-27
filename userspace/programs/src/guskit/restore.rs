//! What was open when Gus Kit ended, however it did, for the next one to open again.
//!
//! A small text file names the drawings in the order of their tabs, each with its file, the copy that the `keeper` made of
//! unsaved work, and where its user looked. It is written when it changed, a few seconds later at most. One Gus Kit of a
//! user has it, by a lock that ends with the program; a second one starts with an empty drawing and leaves it alone.
//!
//! The one that was in front comes first, and then the others behind it, one after another. One that cannot be opened, as from
//! a share that does not answer, keeps its tab with the reason in the status line, and is tried again when it is chosen.
//!
//! A copy that somebody opened and saved since is another drawing. It comes back in the tab as one without a file, so that
//! no save puts it in place of the drawing's own.
use super::{file_io::{self, Completion, Known, Look, Request}, tabs::YOURS, App, Drawing, History, Sight};
use breengel::job::Job;
use std::collections::VecDeque;
use std::fs::File;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const FILE: &str = ".config/breenix/guskit-open";
const EVERY: Duration = Duration::from_secs(2);

/// A drawing that was open.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    pub file: Option<PathBuf>,
    /// What the file held when this drawing was opened or saved there last.
    known: Option<Known>,
    /// The copy with what is not saved.
    copy: Option<PathBuf>,
    name: String,
    look: Look,
    front: bool,
}
/// Whether a tab has its drawing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Load { Done, Waits(Entry), Failed(Entry) }

/// Bytes as a line has them: a percent sign and two digits for what is not plain.
fn escaped(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| if (b' '..=b'~').contains(&b) && b != b'%' { char::from(b).to_string() } else { format!("%{b:02x}") }).collect()
}
fn plain(text: &str) -> Vec<u8> {
    let (mut out, mut rest) = (Vec::new(), text.as_bytes());
    while let Some((&b, more)) = rest.split_first() {
        let code = more.get(..2).filter(|_| b == b'%').and_then(|d| u8::from_str_radix(std::str::from_utf8(d).ok()?, 16).ok());
        (rest, out) = match code { Some(code) => { out.push(code); (&more[2..], out) } None => { out.push(b); (more, out) } };
    }
    out
}
fn write(entries: &[Entry]) -> String {
    let mut text = String::new();
    for e in entries {
        let path = |path: &Path| escaped(path.as_os_str().as_bytes());
        text += "tab\n";
        let lines = [("file", e.file.as_deref().map(path)), ("known", e.known.map(|known| known.to_text())), ("copy", e.copy.as_deref().map(path)), ("name", Some(escaped(e.name.as_bytes()))),
            ("look", Some(format!("{} {} {}", e.look.at.0, e.look.at.1, e.look.zoom))), ("front", e.front.then(|| "yes".into()))];
        for (key, value) in lines { if let Some(value) = value { text += &format!("{key}={value}\n"); } }
    }
    text
}
fn read(text: &str) -> Vec<Entry> {
    let mut entries = Vec::new();
    for line in text.lines() {
        if line == "tab" { entries.push(Entry::default()); continue; }
        let (Some(e), Some((key, value))) = (entries.last_mut(), line.split_once('=')) else { continue };
        let path = || Some(PathBuf::from(std::ffi::OsString::from_vec(plain(value))));
        match key {
            "file" => e.file = path(),
            "copy" => e.copy = path(),
            "known" => e.known = Known::from_text(value),
            "name" => e.name = super::group::plain(&String::from_utf8_lossy(&plain(value))),
            "look" => if let [x, y, zoom] = value.split(' ').filter_map(|n| n.parse::<i64>().ok()).collect::<Vec<_>>()[..] { e.look = Look { at: (x as i32, y as i32), zoom: zoom as u32 }; },
            "front" => e.front = true,
            _ => {}
        }
    }
    entries.retain(|e| e.file.is_some() || e.copy.is_some());
    entries
}

/// What a drawing was read from again.
#[derive(Clone, Copy, PartialEq, Eq)]
enum From { File, Copy, /** Its copy, which somebody else wrote over. */ Changed }
/// A drawing that was read again, and from what, or why it was not.
type Read = Result<(Completion, From), String>;

/// The list, while this Gus Kit has it.
pub struct Book {
    path: PathBuf,
    /// Locked until the program ends.
    _lock: File,
    text: String,
    looked: Option<Instant>,
    writes: Option<Job<std::io::Result<()>>>,
    queue: VecDeque<u32>,
    reads: Option<(u32, Job<Read>)>,
}
impl Book {
    /// Have the list of the user whose home that is, unless another Gus Kit has it.
    pub fn of(home: &Path) -> Option<Self> {
        let path = home.join(FILE);
        std::fs::create_dir_all(path.parent()?).ok()?;
        let lock = File::options().create(true).append(true).open(path.with_extension("lock")).ok()?;
        lock.try_lock().ok()?;
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        Some(Self { path, _lock: lock, text, looked: None, writes: None, queue: VecDeque::new(), reads: None })
    }
}
/// Write the list in place of the old one, so that a power cut leaves one of the two.
fn put(path: &Path, text: &str) -> std::io::Result<()> {
    let new = path.with_extension("new");
    std::fs::write(&new, text)?;
    std::fs::rename(new, path)
}
/// The copy of a drawing, or else its file.
fn load(e: Entry) -> Read {
    // What is left of a damaged file is for somebody to ask for.
    let whole = |done| if let Completion::Damaged { .. } = done { Err("This file is damaged. Open can show what is left of it".to_owned()) } else { Ok(done) };
    let copy = e.copy.map(|copy| file_io::open_copy(copy).and_then(|(done, ours)| Ok((whole(done)?, if ours { From::Copy } else { From::Changed }))));
    match (copy, e.file) {
        (Some(Ok(done)), _) => Ok(done),
        (_, Some(file)) => { let name = file.display().to_string(); Request::Open(file).run().and_then(whole).map(|done| (done, From::File)).map_err(|why| format!("{name}: {why}")) }
        (Some(Err(why)), None) => Err(format!("The copy of this drawing: {why}")),
        (None, None) => Err("nothing is left of this drawing".into()),
    }
}

impl App {
    /// Open the drawings of the last time again: a tab for each now, and what is on them as it comes.
    pub fn open_again(&mut self) {
        let Some(entries) = self.book.as_ref().map(|book| read(&book.text)) else { return };
        let front = entries.iter().position(|e| e.front).unwrap_or(0);
        for (n, e) in entries.into_iter().enumerate() {
            let i = if n == 0 { 0 } else { self.add_page(String::new()) };
            self.tabs.pages[i].name = if n == 0 { e.name.clone() } else { self.free_name(&e.name) };
            self.set_file(i, e.file.clone());
            self.tabs.pages[i].load = Load::Waits(e);
        }
        self.turn_to(front.min(self.tabs.pages.len() - 1));
        let first = self.page().id;
        let ids = self.tabs.pages.iter().filter(|page| page.load != Load::Done).map(|page| page.id);
        if let Some(book) = &mut self.book { book.queue = ids.clone().filter(|id| *id == first).chain(ids.filter(|id| *id != first)).collect(); }
        self.read_next();
    }
    fn read_next(&mut self) {
        let Some(book) = self.book.as_mut().filter(|book| book.reads.is_none()) else { return };
        while let Some(id) = book.queue.pop_front() {
            let Some(page) = self.tabs.pages.iter_mut().find(|page| page.id == id) else { continue };
            let (Load::Waits(e) | Load::Failed(e)) = page.load.clone() else { continue };
            let from = e.clone();
            match Job::start("guskit-restore", move |_| load(from)) {
                Ok(job) => { page.load = Load::Waits(e); book.reads = Some((id, job)); return; }
                Err(_) => page.load = Load::Failed(e),
            }
        }
    }
    /// The drawing that came to the front could not be opened before: try once more.
    pub fn load_again(&mut self) {
        let page = self.page();
        let (id, Load::Failed(_)) = (page.id, &page.load) else { return };
        if let Some(book) = &mut self.book { book.queue.push_front(id); }
        self.read_next();
    }
    /// Whether the drawing in front is still being read.
    pub fn is_loading(&self) -> bool { matches!(self.page().load, Load::Waits(_)) }
    /// Whether one is, so that the window's loop looks for it soon.
    pub fn reads_again(&self) -> bool { self.book.as_ref().is_some_and(|book| book.reads.is_some()) }
    /// Take in the drawing that was read, and note what is open; returns whether the window changed.
    pub fn keep_book(&mut self, now: Instant) -> bool {
        let Some(book) = &mut self.book else { return false };
        if let Some(Err(e)) = book.writes.as_mut().and_then(Job::poll).map(|done| done.unwrap_or(Ok(()))) { eprintln!("Gus Kit: {}: {e}", book.path.display()); }
        let done = book.reads.as_mut().and_then(|(id, job)| Some((*id, job.poll()?)));
        if done.is_some() { book.reads = None; }
        if book.looked.is_none_or(|at| now.duration_since(at) >= EVERY) && !book.writes.as_ref().is_some_and(Job::running) {
            book.looked = Some(now);
            let text = write(&self.entries());
            if let Some(book) = self.book.as_mut().filter(|book| book.text != text) {
                let path = book.path.clone();
                book.text.clone_from(&text);
                book.writes = Job::start("guskit-open", move |_| put(&path, &text)).ok();
            }
        }
        let Some((id, read)) = done else { return false };
        if let Some(i) = self.tabs.pages.iter().position(|page| page.id == id) { self.take_read(i, read.unwrap_or_else(|_| Err("the reader failed".into()))); }
        self.read_next();
        true
    }
    fn take_read(&mut self, i: usize, read: Read) {
        let Load::Waits(e) = self.tabs.pages[i].load.clone() else { return };
        let (image, known, from) = match read {
            Ok((Completion::Opened { image, known, .. }, from)) => (image, known, from),
            Ok(_) => return,
            Err(why) => { self.tabs.pages[i].load = Load::Failed(e); self.set_message(i, why); return; }
        };
        self.tabs.pages[i].load = Load::Done;
        // The copy of a drawing with a file is what the file has not. Of one without, all of it is.
        let mut message = String::new();
        if from == From::Changed {
            message = format!("The copy of unsaved work on \u{201c}{}\u{201d} was changed since. {YOURS}", self.name_at(i));
            if e.file.is_some() {
                let name = self.free_name(&format!("{} (copy)", super::tabs::stem(&self.name_at(i))));
                self.tabs.pages[i].name = name;
                self.set_file(i, None);
            }
        }
        let own = self.file_at(i).is_some();
        let clean = match from { From::File => image.state(), From::Copy if own => [0; 32], _ => Drawing::default().state() };
        let known = match from { From::File => Some(known), From::Copy => e.known, From::Changed => None };
        if let (From::Copy, Some(copy)) = (from, e.copy) { self.keeper.resume(self.tabs.pages[i].id, copy, image.state()); }
        self.set_drawing(i, History::new(image), clean, known);
        let sight = Sight { at: e.look.at, zoom: e.look.zoom };
        self.look_at(i, sight);
        self.set_message(i, message);
    }
    /// This user's own drawings, as the next run has to have them.
    fn entries(&self) -> Vec<Entry> {
        if self.tabs.closed { return Vec::new(); }
        (0..self.tabs.pages.len()).filter(|&i| !self.is_visit(i)).filter_map(|i| {
            let (page, front) = (&self.tabs.pages[i], i == self.tabs.front);
            if let Load::Waits(e) | Load::Failed(e) = &page.load { return Some(Entry { front, ..e.clone() }); }
            let file = self.file_at(i).map(Path::to_path_buf);
            let copy = self.keeper.copy(page.id).filter(|_| self.unsaved_at(i)).map(Path::to_path_buf);
            if file.is_none() && copy.is_none() { return None; }
            // The next run can begin in another folder.
            let file = file.map(|file| std::path::absolute(&file).unwrap_or(file));
            Some(Entry { file, known: self.known_at(i), copy, name: page.name.clone(), look: self.look_kept_at(i), front })
        }).collect()
    }
    /// Note what is open for the last time, once the copies are written.
    pub fn close_book(&mut self) {
        let text = write(&self.entries());
        let Some(mut book) = self.book.take() else { return };
        while book.writes.as_ref().is_some_and(Job::running) { book.writes.as_mut().and_then(Job::poll); std::thread::sleep(Duration::from_millis(1)); }
        if text != book.text { if let Err(e) = put(&book.path, &text) { eprintln!("Gus Kit: {}: {e}", book.path.display()); } }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_comes_back_as_it_was_written() {
        let entry = |file: &str, copy: Option<&str>, name: &str, front| Entry { file: (!file.is_empty()).then(|| file.into()), known: Known::from_text(&format!("{}1", "0a".repeat(32))), copy: copy.map(Into::into), name: name.into(), look: Look { at: (-70_000, 3), zoom: 512 }, front };
        let entries = vec![entry("/home/a b/50% \u{e9}\n=.gus", None, "Untitled", false), entry("", Some("/v/x.gus"), "fish.gus (copy)", true)];
        assert_eq!(read(&write(&entries)), entries);
        // What a line does not say is left as it is, and a drawing of which nothing is left is none.
        assert!(read("copy=/a\ntab\nname=x\nlook=1 2\nwhat\n").is_empty());
    }
}
