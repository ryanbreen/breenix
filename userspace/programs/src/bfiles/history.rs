//! Back and Forward: the folders a window has shown, as a browser keeps them.

#[derive(Debug, Default)]
pub struct History {
    back: Vec<Vec<u8>>,
    forward: Vec<Vec<u8>>,
    current: Vec<u8>,
}

impl History {
    pub fn new(start: &[u8]) -> Self {
        Self { back: Vec::new(), forward: Vec::new(), current: start.to_vec() }
    }

    /// The window showed `folder` by any way but Back and Forward: it goes on the Back list
    /// and the Forward list ends.
    pub fn visit(&mut self, folder: &[u8]) {
        if folder == self.current.as_slice() {
            return;
        }
        let was = std::mem::replace(&mut self.current, folder.to_vec());
        self.back.push(was);
        self.forward.clear();
    }

    /// The folder Back goes to, now the current one.
    pub fn back(&mut self) -> Option<Vec<u8>> {
        let to = self.back.pop()?;
        let was = std::mem::replace(&mut self.current, to.clone());
        self.forward.push(was);
        Some(to)
    }

    /// The folder Forward goes to, now the current one.
    pub fn forward(&mut self) -> Option<Vec<u8>> {
        let to = self.forward.pop()?;
        let was = std::mem::replace(&mut self.current, to.clone());
        self.back.push(was);
        Some(to)
    }

    pub fn can_back(&self) -> bool {
        !self.back.is_empty()
    }

    pub fn can_forward(&self) -> bool {
        !self.forward.is_empty()
    }

    /// Forget folders that are gone (moved to the Trash, or renamed): Back and Forward skip
    /// them rather than show an error.
    pub fn forget(&mut self, gone: &[u8]) {
        let inside = |p: &Vec<u8>| p.as_slice() == gone || (p.starts_with(gone) && p.get(gone.len()) == Some(&b'/'));
        self.back.retain(|p| !inside(p));
        self.forward.retain(|p| !inside(p));
    }
}
