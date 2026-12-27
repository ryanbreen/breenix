//! Keeps a drawing nobody saved: while it has unsaved changes a copy goes to the home folder's
//! "Gus Kit Versions", at most once a minute, and its last state goes there when another one comes to the front, when it
//! closes, and when Gus Kit does. Each drawing has one file, written on a thread of its own. The copy has all of the
//! drawing, and a small picture of it.
use super::{scene::Drawing, file_io::{self, Look}, versions::{self, Publish, Stat}};
use breengel::job::Job;
use libbreenix::atomic_file::{self, SaveResult, StdOperations};
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const EVERY: Duration = Duration::from_secs(60);
/// How often the copies are looked at, whether they are still there.
const LOOK: Duration = Duration::from_secs(2);

/// A copy to write: whose drawing, under what name, and what it holds.
struct Copy { drawing: u32, name: String, image: Drawing, look: Look }
/// The file that holds a drawing's copy, as this program last wrote it.
#[derive(Clone)]
struct Written { path: PathBuf, stat: Stat }
/// What is known of a drawing's copy.
#[derive(Default)]
struct Kept {
    /// The last image handed over, and when.
    last: Option<[u8; 32]>,
    at: Option<Instant>,
    written: Option<Written>,
}

#[derive(Default)]
pub struct Keeper {
    /// Without a folder, as in most tests, nothing is kept.
    folder: Option<PathBuf>,
    /// By the numbers of the open drawings.
    kept: BTreeMap<u32, Kept>,
    queue: VecDeque<Copy>,
    job: Option<(u32, Job<(Option<Written>, Result<(), String>)>)>,
    /// Whether the user has been told that a copy failed; the next good one resets it.
    told: bool,
    looked: Option<Instant>,
}
impl Keeper {
    pub fn new(folder: PathBuf) -> Self { Self { folder: Some(folder), ..Self::default() } }
    pub fn folder(&self) -> Option<&Path> { self.folder.as_deref() }
    /// Whether the minute since a drawing's last copy is over.
    pub fn due(&self, drawing: u32, now: Instant) -> bool {
        self.folder.is_some() && self.kept.get(&drawing).and_then(|kept| kept.at).is_none_or(|at| now.duration_since(at) >= EVERY)
    }
    /// The file with a drawing's copy.
    pub fn copy(&self, drawing: u32) -> Option<&Path> { self.kept.get(&drawing)?.written.as_ref().map(|w| w.path.as_path()) }
    /// A drawing was opened from its copy, which goes on as such.
    pub fn resume(&mut self, drawing: u32, path: PathBuf, state: [u8; 32]) {
        let written = Stat::of(&path).ok().map(|stat| Written { path, stat });
        self.kept.insert(drawing, Kept { last: Some(state), at: Some(Instant::now()), written });
    }
    /// Give up each copy that somebody else wrote over or took away, as when one was opened and saved there: what its
    /// drawing has is in no file now, and is due for a new one.
    pub fn check(&mut self) {
        let under_way = self.job.as_ref().map(|(drawing, _)| *drawing);
        for (_, kept) in self.kept.iter_mut().filter(|(drawing, _)| Some(**drawing) != under_way) {
            if kept.written.as_ref().is_some_and(|w| !Stat::of(&w.path).is_ok_and(|now| now == w.stat)) { *kept = Kept::default(); }
        }
    }
    /// The same every now and then.
    pub fn look(&mut self, now: Instant) {
        if self.looked.is_none_or(|at| now.duration_since(at) >= LOOK) { self.looked = Some(now); self.check(); }
    }
    /// A drawing closed. Its copy stays where it is.
    pub fn forget(&mut self, drawing: u32) { self.kept.remove(&drawing); }
    /// Keep `image`, the unsaved state of the drawing saved as `file`, on which its user looks there. An empty canvas, and a
    /// state already kept, leave nothing.
    pub fn keep(&mut self, drawing: u32, image: &Drawing, look: Look, file: Option<&Path>, now: Instant) {
        if self.folder.is_none() { return; }
        let kept = self.kept.entry(drawing).or_default();
        if kept.last.replace(image.state()) == Some(image.state()) || image.is_bare() { return; }
        kept.at = Some(now);
        // A newer state takes the place of one still waiting.
        self.queue.retain(|copy| copy.drawing != drawing);
        // A PNG, whatever the drawing's own file is: the others flatten lava and slime.
        let name = Path::new(file.and_then(Path::file_name).unwrap_or("Unsaved drawing".as_ref())).with_extension("png").to_string_lossy().into_owned();
        self.queue.push_back(Copy { drawing, name, image: image.clone(), look });
        self.start();
    }
    fn start(&mut self) {
        if self.job.is_some() { return; }
        let (Some(folder), Some(copy)) = (self.folder.clone(), self.queue.pop_front()) else { return };
        let drawing = copy.drawing;
        let written = self.kept.get(&drawing).and_then(|kept| kept.written.clone());
        match Job::start("guskit-keeper", move |_| write(&folder, copy, written)) {
            Ok(job) => self.job = Some((drawing, job)),
            // The next minute tries again.
            Err(_) => self.fail(drawing),
        }
    }
    fn fail(&mut self, drawing: u32) { if let Some(kept) = self.kept.get_mut(&drawing) { kept.last = None; } }
    /// Take in a finished copy, start the next, and say once why copies fail.
    pub fn poll(&mut self) -> Option<String> {
        let (drawing, job) = self.job.as_mut()?;
        let (drawing, result) = (*drawing, job.poll()?);
        self.job = None;
        let (written, result) = result.unwrap_or_else(|_| (None, Err("the copy did not finish".into())));
        if let Some(kept) = self.kept.get_mut(&drawing) { kept.written = written; }
        if result.is_err() { self.fail(drawing); }
        self.start();
        match result {
            Ok(()) => { self.told = false; None }
            Err(why) => {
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
    let encode = |name: &str| file_io::encode_copy(name, &copy.image, copy.look);
    let done = |path: PathBuf, result: SaveResult| match result {
        SaveResult::Saved => match Stat::of(&path) {
            Ok(stat) => (Some(Written { path, stat }), Ok(())),
            Err(e) => (None, Err(e.to_string())),
        },
        SaveResult::Failed(e) | SaveResult::Unconfirmed(e) => (None, Err(e.to_string())),
    };
    if let Some(Written { path, stat }) = written.filter(|w| Stat::of(&w.path).is_ok_and(|now| now == w.stat)) {
        return match encode(&path.to_string_lossy()) {
            Ok(bytes) => match atomic_file::save(&path, &bytes) {
                // The earlier copy is still whole; the next try writes over it.
                SaveResult::Failed(e) => (Some(Written { path, stat }), Err(e.to_string())),
                result => done(path, result),
            },
            Err(e) => (Some(Written { path, stat }), Err(e)),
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
