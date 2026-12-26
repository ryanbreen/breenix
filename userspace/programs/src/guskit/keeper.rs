//! Keeps a drawing nobody saved: while it has unsaved changes a copy goes to the home folder's
//! "Gus Kit Versions", at most once a minute, and its last state goes there when the window leaves
//! it. Each drawing has one file, written on a thread of its own.
use super::{scene::Drawing, file_io::{self, Look}, versions::{self, Publish, Stat}};
use breengel::job::Job;
use libbreenix::atomic_file::{self, SaveResult, StdOperations};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const EVERY: Duration = Duration::from_secs(60);

/// A copy to write: whose drawing, under what name, and what it holds.
struct Copy { drawing: u64, name: String, image: Drawing, look: Look }
/// The file that holds a drawing's copy, as this program last wrote it.
struct Written { drawing: u64, path: PathBuf, stat: Stat }

#[derive(Default)]
pub struct Keeper {
    /// Without a folder, as in most tests, nothing is kept.
    folder: Option<PathBuf>,
    drawing: u64,
    /// The last image handed over, and when.
    last: Option<[u8; 32]>,
    at: Option<Instant>,
    queue: VecDeque<Copy>,
    job: Option<Job<(Option<Written>, Result<(), String>)>>,
    written: Option<Written>,
    /// Whether the user has been told that a copy failed; the next good one resets it.
    told: bool,
}
impl Keeper {
    pub fn new(folder: PathBuf) -> Self { Self { folder: Some(folder), ..Self::default() } }
    pub fn folder(&self) -> Option<&Path> { self.folder.as_deref() }
    /// Whether the minute since the drawing's last copy is over.
    pub fn due(&self, now: Instant) -> bool {
        self.folder.is_some() && self.at.is_none_or(|at| now.duration_since(at) >= EVERY)
    }
    /// Keep `image`, the unsaved state of the drawing saved as `file`, on which its user looks there. An empty canvas, and a
    /// state already kept, leave nothing.
    pub fn keep(&mut self, image: &Drawing, look: Look, file: Option<&Path>, now: Instant) {
        if self.folder.is_none() || self.last == Some(image.state()) { return; }
        self.last = Some(image.state());
        if image.is_bare() { return; }
        self.at = Some(now);
        // A newer state takes the place of one still waiting.
        self.queue.retain(|copy| copy.drawing != self.drawing);
        // A PNG, whatever the drawing's own file is: the others flatten lava and slime.
        let name = Path::new(file.and_then(Path::file_name).unwrap_or("Unsaved drawing".as_ref())).with_extension("png").to_string_lossy().into_owned();
        self.queue.push_back(Copy { drawing: self.drawing, name, image: image.clone(), look });
        self.start();
    }
    /// Another drawing takes this one's place, and gets a file of its own.
    pub fn next_drawing(&mut self) {
        self.drawing += 1;
        self.at = None;
    }
    fn start(&mut self) {
        if self.job.is_some() { return; }
        let (Some(folder), Some(copy)) = (self.folder.clone(), self.queue.pop_front()) else { return };
        let written = self.written.take().filter(|w| w.drawing == copy.drawing);
        match Job::start("guskit-keeper", move |_| write(&folder, copy, written)) {
            Ok(job) => self.job = Some(job),
            // The next minute, or the next drawing, tries again.
            Err(_) => self.last = None,
        }
    }
    /// Take in a finished copy, start the next, and say once why copies fail.
    pub fn poll(&mut self) -> Option<String> {
        let result = self.job.as_mut()?.poll()?;
        self.job = None;
        let (written, result) = result.unwrap_or_else(|_| (None, Err("the copy did not finish".into())));
        self.written = written;
        self.start();
        match result {
            Ok(()) => { self.told = false; None }
            Err(why) => {
                self.last = None;
                (!std::mem::replace(&mut self.told, true)).then(|| format!("Unsaved work is not being kept: {why}"))
            }
        }
    }
    /// Wait for the copies under way, before the program ends.
    pub fn finish(&mut self) -> Result<(), String> {
        let mut failed = Ok(());
        while self.job.is_some() {
            if let Some(why) = self.poll() { failed = Err(why); }
            std::thread::sleep(Duration::from_millis(1));
        }
        failed
    }
}

/// Write `copy` over the drawing's earlier copy, or to a new file if there is none or somebody
/// changed it since. Returns the drawing's file, and why the write failed.
fn write(folder: &Path, copy: Copy, written: Option<Written>) -> (Option<Written>, Result<(), String>) {
    let encode = |name: &str| file_io::encode(name, &copy.image, copy.look);
    let done = |path: PathBuf, result: SaveResult| match result {
        SaveResult::Saved => match Stat::of(&path) {
            Ok(stat) => (Some(Written { drawing: copy.drawing, path, stat }), Ok(())),
            Err(e) => (None, Err(e.to_string())),
        },
        SaveResult::Failed(e) | SaveResult::Unconfirmed(e) => (None, Err(e.to_string())),
    };
    if let Some(Written { path, stat, .. }) = written.filter(|w| Stat::of(&w.path).is_ok_and(|now| now == w.stat)) {
        return match encode(&path.to_string_lossy()) {
            Ok(bytes) => match atomic_file::save(&path, &bytes) {
                // The earlier copy is still whole; the next try writes over it.
                SaveResult::Failed(e) => (Some(Written { drawing: copy.drawing, path, stat }), Err(e.to_string())),
                result => done(path, result),
            },
            Err(e) => (Some(Written { drawing: copy.drawing, path, stat }), Err(e)),
        };
    }
    let bytes = match encode(&copy.name) { Ok(bytes) => bytes, Err(e) => return (None, Err(e)) };
    if let Err(e) = std::fs::create_dir_all(folder) { return (None, Err(e.to_string())); }
    let when = breengel::local_time::in_file_name(breengel::local_time::now());
    for name in versions::version_names(&copy.name, &when) {
        let path = folder.join(name);
        if path.symlink_metadata().is_ok() { continue; }
        let mut publish = Publish::new(StdOperations, None, String::new());
        let result = atomic_file::save_with(&mut publish, &path, &bytes);
        if !publish.taken { return done(path, result); }
    }
    (None, Err("no free file name".into()))
}
