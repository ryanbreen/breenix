//! File work starts only after the requesting input's busy frame commits.
//!
//! A save writes over a file only while the file holds what this window last opened or saved there
//! (`Known`), or after the user has agreed to replace that very file. The old one goes to the
//! versions folder first (`versions`), unless it is this window's own save. Any other file it finds
//! at its path, also one another machine puts there while it runs, stays, and the save comes back
//! as `Exists`.
use super::{canvas::Canvas, scene::{self, Drawing}, save_barrier, versions::{self, Publish, Seen, Stat}};
use files::Error;
pub use files::Look;
use breengel::job::Job;
use libbreenix::atomic_file::{SaveResult, StdOperations};
use libbreenix::crypto::sha256::sha256;
use std::path::{Path, PathBuf};

#[path = "files.rs"]
mod files;
/// The bytes of the PNG `name` that holds `image` whole, however far that goes: its picture is as much smaller as it must be.
pub fn encode(name: &str, image: &Drawing, look: Look) -> Result<Vec<u8>, String> { files::encode(name, image, look, true).map_err(|e| e.to_string()) }

/// Whether a file at that path can hold the drawing itself beside its picture.
pub fn holds_all(path: &Path) -> bool { files::keeps_movement(&path.to_string_lossy()) }

/// What a save does about a file at its path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Over {
    /// Leave it, and ask, unless it holds this very drawing.
    Ask,
    /// The user agreed to replace this one.
    Replace(Seen),
    /// Leave it, and save under the next free name.
    KeepBoth,
}
/// What a drawing's file held when this window last opened or saved it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Known {
    /// Its bytes' SHA-256: a size and a time can stay the same on a share when the bytes do not.
    digest: [u8; 32],
    /// This window wrote it, so the next save over it keeps no version.
    ours: bool,
}
/// The drawing that a question of a save is about, once another one has taken its place: where its user looked on it, and
/// its file.
pub struct Left { pub image: Drawing, pub look: Look, pub file: Option<PathBuf>, pub known: Option<Known> }
pub enum Request {
    /// Save to `path`, or for a drawing with no name to the first free "untitled-1.png". `known` is
    /// for the drawing's own file alone. `look` is where its user looks, and `smaller` says that a drawing that is too large
    /// for a picture may have a smaller one.
    Save { path: Option<PathBuf>, image: Drawing, look: Look, smaller: bool, over: Over, known: Option<Known> },
    Open(PathBuf),
}
pub enum Completion {
    /// `still` if what moves in the drawing does not move in the file.
    Saved { path: PathBuf, clean: [u8; 32], known: Known, still: bool },
    Opened { path: PathBuf, image: Drawing, look: Option<Look>, known: Known },
    /// The drawing `of` is that large, more than a picture can be: ask whether to save a smaller one. `left` if another
    /// drawing has taken its place meanwhile.
    TooLarge { path: Option<PathBuf>, over: Over, size: (i32, i32), of: Box<Left>, left: bool },
    /// Another file is at the save's path, and was left alone: ask what to do about it.
    Exists { path: PathBuf, seen: Seen },
    /// The save of a drawing whose place another one took meanwhile is over: what became of it.
    Earlier(&'static str),
}
pub const EARLIER_SAVED: &str = "The drawing before this one is saved";
/// The drawings that are replaced go there all the same, so nobody has to decide about its name now.
pub const EARLIER_KEPT: &str = "The name was taken. The drawing before this one is in Gus Kit Versions";
const OPENING: &str = "Loading";
impl Request {
    fn status(&self) -> &'static str { if matches!(self, Self::Open(_)) { OPENING } else { "Saving" } }
    /// A failed save names its file, so a save to an unreachable share says which save failed.
    pub fn run(self) -> Result<Completion, String> {
        let what = match &self {
            Self::Open(_) => None,
            Self::Save { path: Some(path), .. } => Some(format!("Save {}", path.display())),
            Self::Save { path: None, .. } => Some("Save".into()),
        };
        let Some(what) = what else { return self.perform() };
        self.perform().map_err(|e| format!("{what} failed: {e}"))
    }
    fn perform(self) -> Result<Completion, String> {
        match self {
            Self::Open(path) => {
                let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
                let files::Opened { drawing: image, look } = files::decode(&path.to_string_lossy(), &bytes)?;
                let known = Known { digest: sha256(&bytes), ours: false };
                Ok(Completion::Opened { path, image, look, known })
            }
            Self::Save { path, image, look, smaller, over, known } => {
                let named = path.is_some();
                let path = path.unwrap_or_else(|| {
                    PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| ".".into())).join("untitled-1.png")
                });
                let bytes = match files::encode(&path.to_string_lossy(), &image, look, smaller) {
                    Ok(bytes) => bytes,
                    Err(Error::TooLarge(w, h)) => {
                        let path = named.then_some(path);
                        return Ok(Completion::TooLarge { of: Box::new(Left { image, look, file: path.clone(), known }), path, over, size: (w, h), left: false });
                    }
                    Err(e) => return Err(e.to_string()),
                };
                let drawing = Saving { image, bytes, known };
                match over {
                    Over::Ask if named => drawing.save(path, None),
                    Over::Replace(seen) => drawing.save(path, Some(seen)),
                    // Each try refuses a taken name, so a name another writer takes meanwhile is
                    // passed over too.
                    Over::Ask | Over::KeepBoth => {
                        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                        let first = (!named).then(|| name.clone()).into_iter();
                        let untitled = (2u64..).map(|n| format!("untitled-{n}.png")).take_while(|_| !named);
                        for name in first.chain(untitled).chain(versions::next_names(&name)) {
                            let path = path.with_file_name(name);
                            if path.symlink_metadata().is_ok() { continue; }
                            if let Some(saved) = drawing.publish(&path, &path, None, true)? { return Ok(saved); }
                        }
                        Err("no free file name".into())
                    }
                }
            }
        }
    }
}

/// A drawing on its way to a file.
struct Saving { image: Drawing, bytes: Vec<u8>, known: Option<Known> }
impl Saving {
    /// Save to `path`, replacing only the file there that the user agreed to replace, or the one
    /// this window opened or saved.
    fn save(&self, path: PathBuf, mut seen: Option<Seen>) -> Result<Completion, String> {
        // A link keeps its name, and the file it leads to is the one saved.
        let file = if path.is_symlink() { std::fs::canonicalize(&path).map_err(|e| e.to_string())? } else { path.clone() };
        let mut keep = true;
        if seen.is_none() {
            match (self.found(&path, &file)?, self.known) {
                (Some(Completion::Exists { seen: Seen::Bytes(now), .. }), Some(known)) if known.digest == now => {
                    (seen, keep) = (Some(Seen::Bytes(now)), !known.ours);
                }
                (Some(found), _) => return Ok(found),
                (None, _) => {}
            }
        }
        match self.publish(&path, &file, seen, keep)? {
            Some(saved) => Ok(saved),
            None => self.found(&path, &file)?.ok_or_else(|| "another program is changing this file; save again".into()),
        }
    }
    /// Write to `file`, called `path` by the user, and `keep` a version of the `seen` file there;
    /// `None` if another file is there.
    fn publish(&self, path: &Path, file: &Path, seen: Option<Seen>, keep: bool) -> Result<Option<Completion>, String> {
        let when = breengel::local_time::in_file_name(breengel::local_time::now());
        let mut publish = Publish::new(StdOperations, seen, when);
        publish.keep = keep;
        match save_barrier::save(&mut publish, file, &self.bytes) {
            SaveResult::Saved => Ok(Some(self.saved(path, Known { digest: sha256(&self.bytes), ours: true }))),
            SaveResult::Failed(_) if publish.taken => Ok(None),
            SaveResult::Failed(e) | SaveResult::Unconfirmed(e) => Err(e.to_string()),
        }
    }
    fn saved(&self, path: &Path, known: Known) -> Completion {
        let still = !files::keeps_movement(&path.to_string_lossy()) && self.image.moves();
        Completion::Saved { path: path.into(), clean: self.image.state(), known, still }
    }
    /// What is at `file`: nothing, this very drawing, which is then saved already, or another.
    fn found(&self, path: &Path, file: &Path) -> Result<Option<Completion>, String> {
        /// A file larger than this is no drawing of ours, and is not read to compare it.
        const LARGEST: u64 = 64 << 20;
        let there = match std::fs::metadata(file) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            there => there.map_err(|e| e.to_string())?,
        };
        if !there.is_file() { return Err("this name belongs to a folder or a device".into()); }
        let path = path.to_path_buf();
        if there.len() > LARGEST { return Ok(Some(Completion::Exists { path, seen: Stat::of(file).map_err(|e| e.to_string())?.seen() })); }
        let bytes = match std::fs::read(file) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            bytes => bytes.map_err(|e| e.to_string())?,
        };
        // Another encoding of what this save would write is the same drawing. A picture that only looks like it is not:
        // it can lack a shape that lies hidden, or have one that was removed.
        let holds = |bytes: &[u8]| files::decode(&path.to_string_lossy(), bytes).ok().map(|opened| opened.drawing.state());
        let same = bytes == self.bytes || holds(&bytes).is_some_and(|there| holds(&self.bytes) == Some(there));
        let digest = sha256(&bytes);
        if same {
            // Nothing was written: the file is as much this window's own as it was.
            let known = self.known.filter(|known| known.digest == digest).unwrap_or(Known { digest, ours: false });
            return Ok(Some(self.saved(&path, known)));
        }
        Ok(Some(Completion::Exists { path, seen: Seen::Bytes(digest) }))
    }
}

#[derive(Default)]
pub enum State {
    #[default] Idle,
    /// Each with whether another drawing has taken the place of the one that is saved.
    Pending(Request, bool),
    Running(&'static str, Job<Result<Completion, String>>, bool),
}
impl State {
    pub fn status(&self) -> Option<&'static str> {
        match self { Self::Idle => None, Self::Pending(request, _) => Some(request.status()), Self::Running(status, ..) => Some(status) }
    }
    pub fn busy(&self) -> bool { !matches!(self, Self::Idle) }
    pub fn queue(&mut self, request: Request) -> Result<&'static str, String> {
        if let Some(status) = self.status() { return Err(format!("{status}: file operation already in progress")); }
        let status = request.status();
        *self = Self::Pending(request, false);
        Ok(status)
    }
    pub fn start(&mut self) -> Result<(), String> {
        if !matches!(self, Self::Pending(..)) { return Ok(()); }
        let Self::Pending(request, left) = std::mem::take(self) else { unreachable!() };
        let status = request.status();
        let job = Job::start("guskit-file", move |_| request.run()).map_err(|e| e.to_string())?;
        *self = Self::Running(status, job, left);
        Ok(())
    }
    pub fn poll(&mut self) -> Option<Result<Completion, String>> {
        let Self::Running(_, job, left) = self else { return None };
        let (result, left) = (job.poll()?, *left);
        *self = Self::Idle;
        let result = result.unwrap_or_else(|_| Err("File worker failed".into()));
        Some(match result {
            Ok(Completion::Saved { .. }) if left => Ok(Completion::Earlier(EARLIER_SAVED)),
            Ok(Completion::Exists { .. }) if left => Ok(Completion::Earlier(EARLIER_KEPT)),
            Ok(Completion::TooLarge { path, over, size, of, .. }) => Ok(Completion::TooLarge { path, over, size, of, left }),
            result => result,
        })
    }
    /// Another drawing takes the place of the one that is being saved. The save goes on, and neither its name nor
    /// the leave to write over its file is the new drawing's.
    pub fn leave(&mut self) {
        if let Self::Pending(Request::Save { .. }, left) | Self::Running(_, _, left) = self { *left = true; }
    }
    /// Give up an image being read, as from a share that does not answer. A save goes on: the
    /// file may already be half written. Returns whether there was one to give up.
    pub fn cancel_open(&mut self) -> bool {
        let opening = matches!(self, Self::Pending(Request::Open(_), _) | Self::Running(OPENING, ..));
        if opening { *self = Self::Idle; }
        opening
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::versions::FOLDER;

    fn listed(dir: &Path) -> Vec<(String, Vec<u8>)> {
        let mut files: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap()).filter(|e| e.path().is_file())
            .map(|e| (e.file_name().into_string().unwrap(), std::fs::read(e.path()).unwrap())).collect();
        files.sort();
        files
    }
    /// The one file kept in `dir`'s versions folder, as (name's start, its bytes).
    fn versions(dir: &Path) -> Vec<Vec<u8>> {
        listed(&dir.join(FOLDER)).into_iter().map(|(name, bytes)| {
            assert!(name.starts_with("cat (") && name.ends_with(".png"), "{name}");
            bytes
        }).collect()
    }

    /// A save finds the other machine's file, asks, and replaces only the file it asked about; every
    /// drawing that had the name is kept.
    #[test]
    fn a_save_replaces_only_the_file_it_asked_about_and_keeps_every_other() {
        let dir = std::env::temp_dir().join(format!("guskit-replace-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cat.png");
        let picture = |x: i32| { let mut c = Canvas::new(8, 8); c.pencil(&[(x, 1)], [9, 9, 9]); Drawing::on_paper(&c) };
        let save = |x: i32, over: Over| Request::Save { path: Some(path.clone()), image: picture(x), look: Look::default(), smaller: false, over, known: None }.run();
        let bytes = |x: i32| files::encode("cat.png", &picture(x), Look::default(), false).unwrap();
        let exists = |result: Result<Completion, String>| match result { Ok(Completion::Exists { seen, .. }) => seen, _ => panic!("the save did not ask") };
        let saved = |result: Result<Completion, String>| match result { Ok(Completion::Saved { path, .. }) => path, Err(e) => panic!("{e}"), _ => panic!("asked") };

        saved(save(1, Over::Ask));
        let written = Stat::of(&path).unwrap();
        saved(save(1, Over::Ask));
        assert_eq!(Stat::of(&path).unwrap(), written, "the same drawing is not written again");

        let seen = exists(save(2, Over::Ask));
        assert_eq!(std::fs::read(&path).unwrap(), bytes(1));
        // The other machine saves while the question is open: Replace was not about that file.
        std::fs::write(&path, bytes(3)).unwrap();
        let seen_now = exists(save(2, Over::Replace(seen)));
        assert_eq!((listed(&dir), dir.join(FOLDER).exists()), (vec![("cat.png".into(), bytes(3))], false));
        saved(save(2, Over::Replace(seen_now)));
        assert_eq!((listed(&dir), versions(&dir)), (vec![("cat.png".into(), bytes(2))], vec![bytes(3)]));

        // The listing's file, by its size and time.
        let there = std::fs::metadata(&path).unwrap();
        let modified = std::os::unix::fs::MetadataExt::mtime(&there);
        exists(save(4, Over::Replace(Seen::Listed { size: there.len() + 1, modified: Some(modified) })));
        saved(save(4, Over::Replace(Seen::Listed { size: there.len(), modified: Some(modified) })));
        let mut kept = versions(&dir);
        kept.sort();
        let mut both = vec![bytes(2), bytes(3)];
        both.sort();
        assert_eq!((listed(&dir), kept), (vec![("cat.png".into(), bytes(4))], both));

        assert_eq!(saved(save(5, Over::KeepBoth)), dir.join("cat 2.png"));
        assert_eq!(std::fs::read(&path).unwrap(), bytes(4));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// This window's own save is replaced without a version. A file that somebody else saves after the
    /// save looked stays, also with the same size and time, and nothing else is left in the folder.
    #[test]
    fn its_own_file_is_replaced_only_while_it_holds_what_was_looked_at() {
        use libbreenix::atomic_file::Operations;
        let dir = std::env::temp_dir().join(format!("guskit-own-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cat.png");
        std::fs::write(&path, b"ours 1").unwrap();
        let time = std::fs::metadata(&path).unwrap().modified().unwrap();
        for (there, taken) in [(b"ours 1", false), (b"theirs", true)] {
            std::fs::write(&path, there).unwrap();
            std::fs::File::options().write(true).open(&path).unwrap().set_modified(time).unwrap();
            let mut ops = Publish::new(StdOperations, Some(Seen::Bytes(sha256(b"ours 1"))), "now".into());
            ops.keep = false;
            let result = libbreenix::atomic_file::save_with(&mut ops, &path, b"ours 2");
            assert_eq!((matches!(result, SaveResult::Saved), ops.taken), (!taken, taken));
            assert_eq!(listed(&dir), [("cat.png".into(), if taken { there.to_vec() } else { b"ours 2".to_vec() })]);
        }
        // Theirs comes in the moment the name is free: both stay.
        std::fs::write(&path, b"ours 1").unwrap();
        let mut ops = Publish::new(StdOperations, Some(Seen::Bytes(sha256(b"ours 1"))), "now".into());
        ops.keep = false;
        assert_eq!(ops.move_old(&path).unwrap(), Some(dir.join("cat (now).png")));
        std::fs::write(&path, b"theirs").unwrap();
        let (temp, _) = ops.create_temp(&path).unwrap();
        assert!(ops.rename(&temp, &path).is_err() && ops.taken);
        std::fs::remove_file(temp).unwrap();
        assert_eq!(listed(&dir), [("cat (now).png".into(), b"ours 1".to_vec()), ("cat.png".into(), b"theirs".to_vec())]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Both machines save the same new name at once: the second to finish finds the first's file.
    /// And with no versions folder to be had, the save stops, the old file as it was.
    #[test]
    fn a_name_taken_during_the_save_is_kept_and_no_folder_means_no_save() {
        let dir = std::env::temp_dir().join(format!("guskit-taken-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cat.png");
        let mut ops = Publish::new(StdOperations, None, "now".into());
        let (temp, _) = libbreenix::atomic_file::Operations::create_temp(&mut ops, &path).unwrap();
        std::fs::write(&path, b"theirs").unwrap();
        assert!(libbreenix::atomic_file::Operations::rename(&mut ops, &temp, &path).is_err() && ops.taken);
        std::fs::remove_file(temp).unwrap();
        assert_eq!(listed(&dir), [("cat.png".into(), b"theirs".to_vec())]);

        std::fs::write(dir.join(FOLDER), b"a file has the folder's name").unwrap();
        let before = listed(&dir);
        let seen = Seen::Bytes(sha256(b"theirs"));
        let mut dot = Canvas::new(1, 1);
        dot.pencil(&[(0, 0)], [9; 3]);
        let result = Request::Save { path: Some(path), image: Drawing::on_paper(&dot), look: Look::default(), smaller: false, over: Over::Replace(seen), known: None }.run();
        assert!(result.err().is_some_and(|e| e.contains("cat.png") && e.contains(FOLDER)));
        assert_eq!(listed(&dir), before);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
