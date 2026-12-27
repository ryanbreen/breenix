//! File work starts only after the requesting input's busy frame commits.
//!
//! A save writes over a file only while the file holds what this window last opened or saved there
//! (`Known`), or after the user has agreed to replace that very file. The old one goes to the
//! versions folder first (`versions`), unless it is this window's own save. Any other file it finds
//! at its path, also one another machine puts there while it runs, stays, and the save comes back
//! as `Exists`.
use super::{canvas::Canvas, scene::{self, Drawing}, save_barrier, versions::{self, Publish, Seen, Stat}};
use files::{Error, Trouble};
pub use files::{begins, encode, encode_copy, fit, is_drawing, png, shrink, small, Look, Picture, ENDING, TINY_WITHIN};
use breengel::job::Job;
use libbreenix::atomic_file::{SaveResult, StdOperations};
use libbreenix::crypto::sha256::sha256;
use std::path::{Path, PathBuf};

#[path = "files.rs"]
mod files;
/// Open a copy of unsaved work, and tell whether it still is one: a save over it makes it a drawing of its own.
pub fn open_copy(path: PathBuf) -> Result<(Completion, bool), String> {
    let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
    Ok((opened(path, &bytes)?, files::is_copy(&bytes)))
}
fn opened(path: PathBuf, bytes: &[u8]) -> Result<Completion, String> {
    match files::decode(bytes) {
        Ok(files::Opened { drawing: image, look }) => Ok(Completion::Opened { path, image, look, known: Known { digest: sha256(bytes), ours: false } }),
        Err(Trouble::Damaged(Some(files::Opened { drawing: image, look }))) => Ok(Completion::Damaged { path, image, look }),
        Err(why) => Err(why.to_string()),
    }
}

/// Where the drawing that was opened from that file, or is to go there, is saved: beside a picture, which stays as it is.
pub fn drawing_beside(path: PathBuf) -> PathBuf {
    if is_drawing(&path) { return path; }
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("png") || e.eq_ignore_ascii_case("bmp")) { return path.with_extension(ENDING); }
    let mut name = path.into_os_string();
    name.push(".");
    name.push(ENDING);
    name.into()
}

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
impl Known {
    /// The digest in hexadecimal digits, and a 1 for a file that this window wrote.
    pub fn to_text(self) -> String { self.digest.iter().map(|b| format!("{b:02x}")).chain([u8::from(self.ours).to_string()]).collect() }
    pub fn from_text(text: &str) -> Option<Self> {
        let (digits, ours) = text.split_at_checked(64)?;
        let mut digest = [0; 32];
        for (i, b) in digest.iter_mut().enumerate() { *b = u8::from_str_radix(digits.get(2 * i..2 * i + 2)?, 16).ok()?; }
        Some(Self { digest, ours: ours == "1" })
    }
}
pub enum Request {
    /// Save to `path`, or for a drawing with no name to the first free "untitled-1.gus". `known` is
    /// for the drawing's own file alone. `look` is where its user looks.
    Save { path: Option<PathBuf>, image: Drawing, look: Look, over: Over, known: Option<Known> },
    /// Write a picture of the drawing to the PNG `path`.
    Export { path: PathBuf, image: Drawing, look: Look, picture: Picture, over: Over },
    Open(PathBuf),
}
pub enum Completion {
    Saved { path: PathBuf, clean: [u8; 32], known: Known },
    /// `still` if what moves in the drawing does not move in the picture.
    Exported { path: PathBuf, still: bool },
    Opened { path: PathBuf, image: Drawing, look: Option<Look>, known: Known },
    /// The file is damaged, and this can still be read of it.
    Damaged { path: PathBuf, image: Drawing, look: Option<Look> },
    /// The drawing is that large, more than a picture can be: ask whether to export a smaller one.
    TooLarge { path: PathBuf, over: Over, size: (i32, i32) },
    /// Another file is at the save's path, and was left alone: ask what to do about it.
    Exists { path: PathBuf, seen: Seen },
}
const OPENING: &str = "Loading";
impl Request {
    fn status(&self) -> &'static str { match self { Self::Open(_) => OPENING, Self::Export { .. } => "Exporting", Self::Save { .. } => "Saving" } }
    /// A failed save names its file, so a save to an unreachable share says which save failed.
    pub fn run(self) -> Result<Completion, String> {
        let what = match &self {
            Self::Open(_) => None,
            Self::Save { path: Some(path), .. } => Some(format!("Save {}", path.display())),
            Self::Save { path: None, .. } => Some("Save".into()),
            Self::Export { path, .. } => Some(format!("Export {}", path.display())),
        };
        let Some(what) = what else { return self.perform() };
        self.perform().map_err(|e| format!("{what} failed: {e}"))
    }
    fn perform(self) -> Result<Completion, String> {
        match self {
            Self::Open(path) => {
                let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
                opened(path, &bytes)
            }
            Self::Save { path, image, look, over, known } => {
                let bytes = encode(&image, look).map_err(|e| e.to_string())?;
                Saving { image, bytes, known }.write(path, over)
            }
            Self::Export { path, image, look, picture, over } => {
                let bytes = match files::export(&image, look, picture) {
                    Ok(bytes) => bytes,
                    Err(Error::TooLarge(w, h)) => return Ok(Completion::TooLarge { path, over, size: (w, h) }),
                    Err(e) => return Err(e.to_string()),
                };
                let still = image.moves();
                Saving { image, bytes, known: None }.write(Some(path), over).map(|done| match done { Completion::Saved { path, .. } => Completion::Exported { path, still }, other => other })
            }
        }
    }
}

/// A drawing on its way to a file.
struct Saving { image: Drawing, bytes: Vec<u8>, known: Option<Known> }
impl Saving {
    /// Write it to `path`, or one without a name to the first free one.
    fn write(&self, path: Option<PathBuf>, over: Over) -> Result<Completion, String> {
        let named = path.is_some();
        let path = path.unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| ".".into())).join("untitled-1.gus")
        });
        match over {
            Over::Ask if named => self.save(path, None),
            Over::Replace(seen) => self.save(path, Some(seen)),
            // Each try refuses a taken name, so a name another writer takes meanwhile is
            // passed over too.
            Over::Ask | Over::KeepBoth => {
                let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                let first = (!named).then(|| name.clone()).into_iter();
                let untitled = (2u64..).map(|n| format!("untitled-{n}.gus")).take_while(|_| !named);
                for name in first.chain(untitled).chain(versions::next_names(&name)) {
                    let path = path.with_file_name(name);
                    if path.symlink_metadata().is_ok() { continue; }
                    if let Some(saved) = self.publish(&path, &path, None, true)? { return Ok(saved); }
                }
                Err("no free file name".into())
            }
        }
    }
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
    fn saved(&self, path: &Path, known: Known) -> Completion { Completion::Saved { path: path.into(), clean: self.image.state(), known } }
    /// What is at `file`: nothing, this very drawing, which is then saved already, or another.
    fn found(&self, path: &Path, file: &Path) -> Result<Option<Completion>, String> {
        /// A file larger than this is not read to compare it, unless this window opened or saved it.
        const LARGEST: u64 = 64 << 20;
        let there = match std::fs::metadata(file) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            there => there.map_err(|e| e.to_string())?,
        };
        if !there.is_file() { return Err("this name belongs to a folder or a device".into()); }
        let path = path.to_path_buf();
        if there.len() > LARGEST && self.known.is_none() { return Ok(Some(Completion::Exists { path, seen: Stat::of(file).map_err(|e| e.to_string())?.seen() })); }
        let bytes = match std::fs::read(file) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            bytes => bytes.map_err(|e| e.to_string())?,
        };
        // Another encoding of what this save would write is the same drawing. A picture that only looks like it is not:
        // it can lack a shape that lies hidden, or have one that was removed.
        let holds = |bytes: &[u8]| files::decode(bytes).ok().map(|opened| opened.drawing.state());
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
    Pending(Request),
    Running(&'static str, Job<Result<Completion, String>>),
}
impl State {
    pub fn status(&self) -> Option<&'static str> {
        match self { Self::Idle => None, Self::Pending(request) => Some(request.status()), Self::Running(status, _) => Some(status) }
    }
    pub fn busy(&self) -> bool { !matches!(self, Self::Idle) }
    pub fn queue(&mut self, request: Request) -> Result<&'static str, String> {
        if let Some(status) = self.status() { return Err(format!("{status}: file operation already in progress")); }
        let status = request.status();
        *self = Self::Pending(request);
        Ok(status)
    }
    pub fn start(&mut self) -> Result<(), String> {
        if !matches!(self, Self::Pending(..)) { return Ok(()); }
        let Self::Pending(request) = std::mem::take(self) else { unreachable!() };
        let status = request.status();
        let job = Job::start("guskit-file", move |_| request.run()).map_err(|e| e.to_string())?;
        *self = Self::Running(status, job);
        Ok(())
    }
    pub fn poll(&mut self) -> Option<Result<Completion, String>> {
        let Self::Running(_, job) = self else { return None };
        let result = job.poll()?;
        *self = Self::Idle;
        Some(result.unwrap_or_else(|_| Err("File worker failed".into())))
    }
    /// Give up an image being read, as from a share that does not answer. A save goes on: the
    /// file may already be half written. Returns whether there was one to give up.
    pub fn cancel_open(&mut self) -> bool {
        let opening = matches!(self, Self::Pending(Request::Open(_)) | Self::Running(OPENING, ..));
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
            assert!(name.starts_with("cat (") && name.ends_with(".gus"), "{name}");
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
        let path = dir.join("cat.gus");
        let picture = |x: i32| { let mut c = Canvas::new(8, 8); c.pencil(&[(x, 1)], [9, 9, 9]); Drawing::on_paper(&c) };
        let save = |x: i32, over: Over| Request::Save { path: Some(path.clone()), image: picture(x), look: Look::default(), over, known: None }.run();
        let bytes = |x: i32| encode(&picture(x), Look::default()).unwrap();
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
        assert_eq!((listed(&dir), dir.join(FOLDER).exists()), (vec![("cat.gus".into(), bytes(3))], false));
        saved(save(2, Over::Replace(seen_now)));
        assert_eq!((listed(&dir), versions(&dir)), (vec![("cat.gus".into(), bytes(2))], vec![bytes(3)]));

        // The listing's file, by its size and time.
        let there = std::fs::metadata(&path).unwrap();
        let modified = std::os::unix::fs::MetadataExt::mtime(&there);
        exists(save(4, Over::Replace(Seen::Listed { size: there.len() + 1, modified: Some(modified) })));
        saved(save(4, Over::Replace(Seen::Listed { size: there.len(), modified: Some(modified) })));
        let mut kept = versions(&dir);
        kept.sort();
        let mut both = vec![bytes(2), bytes(3)];
        both.sort();
        assert_eq!((listed(&dir), kept), (vec![("cat.gus".into(), bytes(4))], both));

        assert_eq!(saved(save(5, Over::KeepBoth)), dir.join("cat 2.gus"));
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
        let path = dir.join("cat.gus");
        std::fs::write(&path, b"ours 1").unwrap();
        let time = std::fs::metadata(&path).unwrap().modified().unwrap();
        for (there, taken) in [(b"ours 1", false), (b"theirs", true)] {
            std::fs::write(&path, there).unwrap();
            std::fs::File::options().write(true).open(&path).unwrap().set_modified(time).unwrap();
            let mut ops = Publish::new(StdOperations, Some(Seen::Bytes(sha256(b"ours 1"))), "now".into());
            ops.keep = false;
            let result = libbreenix::atomic_file::save_with(&mut ops, &path, b"ours 2");
            assert_eq!((matches!(result, SaveResult::Saved), ops.taken), (!taken, taken));
            assert_eq!(listed(&dir), [("cat.gus".into(), if taken { there.to_vec() } else { b"ours 2".to_vec() })]);
        }
        // Theirs comes in the moment the name is free: both stay.
        std::fs::write(&path, b"ours 1").unwrap();
        let mut ops = Publish::new(StdOperations, Some(Seen::Bytes(sha256(b"ours 1"))), "now".into());
        ops.keep = false;
        assert_eq!(ops.move_old(&path).unwrap(), Some(dir.join("cat (now).gus")));
        std::fs::write(&path, b"theirs").unwrap();
        let (temp, _) = ops.create_temp(&path).unwrap();
        assert!(ops.rename(&temp, &path).is_err() && ops.taken);
        std::fs::remove_file(temp).unwrap();
        assert_eq!(listed(&dir), [("cat (now).gus".into(), b"ours 1".to_vec()), ("cat.gus".into(), b"theirs".to_vec())]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Both machines save the same new name at once: the second to finish finds the first's file.
    /// And with no versions folder to be had, the save stops, the old file as it was.
    #[test]
    fn a_name_taken_during_the_save_is_kept_and_no_folder_means_no_save() {
        let dir = std::env::temp_dir().join(format!("guskit-taken-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cat.gus");
        let mut ops = Publish::new(StdOperations, None, "now".into());
        let (temp, _) = libbreenix::atomic_file::Operations::create_temp(&mut ops, &path).unwrap();
        std::fs::write(&path, b"theirs").unwrap();
        assert!(libbreenix::atomic_file::Operations::rename(&mut ops, &temp, &path).is_err() && ops.taken);
        std::fs::remove_file(temp).unwrap();
        assert_eq!(listed(&dir), [("cat.gus".into(), b"theirs".to_vec())]);

        std::fs::write(dir.join(FOLDER), b"a file has the folder's name").unwrap();
        let before = listed(&dir);
        let seen = Seen::Bytes(sha256(b"theirs"));
        let mut dot = Canvas::new(1, 1);
        dot.pencil(&[(0, 0)], [9; 3]);
        let result = Request::Save { path: Some(path), image: Drawing::on_paper(&dot), look: Look::default(), over: Over::Replace(seen), known: None }.run();
        assert!(result.err().is_some_and(|e| e.contains("cat.gus") && e.contains(FOLDER)));
        assert_eq!(listed(&dir), before);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
