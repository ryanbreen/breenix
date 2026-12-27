//! Small pictures of files, for the cards of one's own templates (`super::shelf`) and the rows of the file picker. A
//! drawing's file has one of its own near its beginning, so that a large drawing on a share shows at once.
use super::file_io::{self, Completion, Request};
use breengel::job::Job;
use libbui::widget::{file_browser::PICTURE, file_picker::FilePicker};
use libcollab::wire::Area;
use libgfx::blit::Texture;
use std::ffi::OsString;
use std::io::Read;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, TryRecvError};

/// The picture of what a file holds as large as it fits in that size, as a PNG; `None` for one that Gus Kit cannot open.
pub fn of(path: &Path, size: (usize, usize)) -> Option<Vec<u8>> {
    // A file that nobody could foresee stops its own picture alone.
    std::panic::catch_unwind(|| make(path, size)).ok().flatten()
}
fn make(path: &Path, (w, h): (usize, usize)) -> Option<Vec<u8>> {
    let mut beginning = Vec::new();
    std::fs::File::open(path).and_then(|file| file.take(file_io::TINY_WITHIN).read_to_end(&mut beginning)).ok()?;
    let (rgb, from) = file_io::small(&beginning).or_else(|| {
        let Ok(Completion::Opened { image, .. }) = Request::Open(path.into()).run() else { return None };
        // Colored paper with nothing on it is as large as the place for it.
        let used = image.used().unwrap_or(Area::new(0, 0, w as i32, h as i32));
        // From so far off that a pixel is the mean of a few.
        let far = (0..31).take_while(|far| used.w >> far >= 2 * w as i32 || used.h >> far >= 2 * h as i32).last().unwrap_or(0);
        let seen = Area::new(used.x >> far, used.y >> far, (used.w >> far).max(1), (used.h >> far).max(1));
        Some((image.part_from(seen, far).still(), (seen.w as usize, seen.h as usize)))
    })?;
    let to = file_io::fit(from, (w, h));
    file_io::png(file_io::shrink(&rgb, from, to)?, to)
}

/// What a thread of its own finds for the rows of the picker that are in view.
#[derive(Default)]
pub struct Glimpses { reader: Option<(Job<()>, Receiver<(Vec<u8>, Option<Vec<u8>>)>)> }
impl Glimpses {
    /// Whether pictures are still to come.
    pub fn working(&self) -> bool { self.reader.is_some() }
    /// Give the picker the pictures that are made, and have those made that it still needs.
    pub fn fill(&mut self, picker: &mut FilePicker, scale: i32) {
        while let Some((_, made)) = &self.reader {
            match made.try_recv() {
                Ok((path, png)) => picker.set_picture(path, png.and_then(|png| Texture::from_decoded(libimg::Decoded::png(&png).ok()?).ok())),
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => self.reader = None,
            }
        }
        let wanted = picker.browser().wanted_pictures();
        if wanted.is_empty() { return; }
        let size = ((PICTURE.0 * scale) as usize, (PICTURE.1 * scale) as usize);
        let (to, made) = channel();
        self.reader = Job::start("guskit-glimpses", move |_| {
            for path in wanted {
                let png = of(&PathBuf::from(OsString::from_vec(path.clone())), size);
                // Nobody looks any more.
                if to.send((path, png)).is_err() { return; }
            }
        }).ok().map(|job| (job, made));
    }
}
