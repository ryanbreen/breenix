//! Folder reading for libbui's file browser, off the drawing thread, and the places a
//! Breenix desktop offers.
//!
//! [`Reader`] answers each folder on a thread of its own, so a slow or lost Samba share holds
//! only its own read: the window keeps drawing, the folder's row says it is loading, and other
//! folders still arrive. A shell polls it through `FileBrowser::exchange` and, while
//! `FileBrowser::loading()` says a read is out, waits on a short timer instead of for input.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::sync::mpsc::{channel, Receiver, Sender};

use libbui::widget::file_browser::{Answer, Clock, Entry, FolderSource, Place, PlaceIcon};
use libbui::widget::file_picker::PickerSource;

use crate::local_time;

/// One folder made, or why it could not be.
type Made = (Vec<u8>, Result<(), Vec<u8>>);

/// Reads folders on worker threads (see the module's documentation), and makes them there for
/// the file picker's New Folder.
pub struct Reader {
    sent: Sender<Answer>,
    answers: Receiver<Answer>,
    out: BTreeSet<Vec<u8>>,
    made_sent: Sender<Made>,
    made: Receiver<Made>,
}

impl Default for Reader {
    fn default() -> Self {
        Self::new()
    }
}

impl Reader {
    pub fn new() -> Self {
        let (sent, answers) = channel();
        let (made_sent, made) = channel();
        Self { sent, answers, out: BTreeSet::new(), made_sent, made }
    }

    /// Whether a read has not come back yet.
    pub fn busy(&self) -> bool {
        !self.out.is_empty()
    }
}

impl FolderSource for Reader {
    fn request(&mut self, path: &[u8]) {
        // One read of a folder at a time: a stuck share is not asked again and again.
        if !self.out.insert(path.to_vec()) {
            return;
        }
        let sent = self.sent.clone();
        let path = path.to_vec();
        let spawned = std::thread::Builder::new().name("folder-reader".into()).spawn({
            let path = path.clone();
            move || {
                let listing = read(&path);
                let _ = sent.send((path, listing));
            }
        });
        if let Err(e) = spawned {
            // No thread to spare. Reading here would hold the drawing thread on a slow share,
            // so the folder's row shows why instead; a refresh asks again.
            let mut message = b"No thread to read this folder: ".to_vec();
            message.extend_from_slice(e.to_string().as_bytes());
            let _ = self.sent.send((path, Err(message)));
        }
    }

    fn poll(&mut self) -> Option<Answer> {
        let answer = self.answers.try_recv().ok()?;
        self.out.remove(&answer.0);
        Some(answer)
    }

    fn clock(&self) -> Option<Clock> {
        Some(Clock { now: local_time::now(), zone: local_time::zone(), offset: local_time::offset })
    }
}

impl PickerSource for Reader {
    fn make_folder(&mut self, path: &[u8]) {
        let path = path.to_vec();
        let make = |path: &[u8]| std::fs::create_dir(Path::new(OsStr::from_bytes(path))).map_err(|e| e.to_string().into_bytes());
        let sent = self.made_sent.clone();
        let spawned = std::thread::Builder::new().name("folder-maker".into()).spawn({
            let path = path.clone();
            move || {
                let result = make(&path);
                let _ = sent.send((path, result));
            }
        });
        if spawned.is_err() {
            let result = make(&path);
            let _ = self.made_sent.send((path, result));
        }
    }

    fn made(&mut self) -> Option<Made> {
        self.made.try_recv().ok()
    }
}

/// One folder's entries, following links (a link to a folder lists as a folder; a dangling
/// link as a file), or the system's message for why it could not be read.
pub fn read(path: &[u8]) -> Result<Vec<Entry>, Vec<u8>> {
    let dir = Path::new(OsStr::from_bytes(path));
    let message = |e: std::io::Error| e.to_string().into_bytes();
    let mut out = Vec::new();
    for item in std::fs::read_dir(dir).map_err(message)? {
        let item = item.map_err(message)?;
        let meta = std::fs::metadata(item.path()).or_else(|_| item.metadata());
        let name = item.file_name().as_bytes().to_vec();
        out.push(match meta {
            Ok(m) => Entry {
                name,
                is_dir: m.is_dir(),
                size: m.len(),
                modified: Some(m.mtime()),
                executable: m.permissions().mode() & 0o111 != 0,
            },
            Err(_) => Entry { name, is_dir: false, size: 0, modified: None, executable: false },
        });
    }
    Ok(out)
}

/// The places a Breenix desktop offers: Home, Shared while the family share is mounted at
/// /mnt/shared, and Computer.
pub fn places(home: &[u8]) -> Vec<Place> {
    let mut out = Vec::new();
    if !home.is_empty() {
        out.push(Place::new(b"Home", home, PlaceIcon::Home));
    }
    if mounted(b"/mnt/shared") {
        out.push(Place::new(b"Shared", b"/mnt/shared", PlaceIcon::Shared));
    }
    out.push(Place::new(b"Computer", b"/", PlaceIcon::Computer));
    out
}

/// The home folder, from HOME.
pub fn home() -> Vec<u8> {
    std::env::var_os("HOME").map(|h| h.as_bytes().to_vec()).filter(|h| !h.is_empty()).unwrap_or_else(|| b"/".to_vec())
}

/// Whether /proc/mounts lists a file system mounted at `path` (its second field).
fn mounted(path: &[u8]) -> bool {
    std::fs::read("/proc/mounts").is_ok_and(|table| {
        table.split(|&b| b == b'\n').any(|line| line.split(|&b| b == b' ').nth(1) == Some(path))
    })
}
