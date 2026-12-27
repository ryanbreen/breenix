use crate::{Backend, Namespace, OPERATION_TIMEOUT};
use std::time::Instant;
use ufs_abi::{
    payload::{Attr, Reader, SetTimes, Writer},
    Op, Request, MAX_DATA,
};

fn name<'a>(r: &mut Reader<'a>) -> Result<&'a str, i32> {
    std::str::from_utf8(r.name().map_err(|_| 22)?).map_err(|_| 22)
}
fn attr(a: Attr) -> Result<Vec<u8>, i32> {
    let mut b = vec![0; Attr::SIZE];
    a.encode(&mut b).map_err(|_| 22)?;
    Ok(b)
}

impl<B: Backend> Namespace<B> {
    pub fn serve(&mut self, req: &Request<'_>, now: u64) -> Result<Vec<u8>, i32> {
        let mut r = Reader::new(req.payload);
        match req.op {
            Op::Lookup => {
                let n = name(&mut r)?;
                r.finish().map_err(|_| 22)?;
                attr(self.lookup(req.node, n, now)?)
            }
            Op::Getattr => {
                let handle = if req.payload.is_empty() { None } else { Some(r.u64().map_err(|_| 22)?) };
                r.finish().map_err(|_| 22)?;
                attr(match handle {
                    Some(handle) => self.held_attr(req.node, handle, None, now)?,
                    None => self.getattr(req.node, now)?,
                })
            }
            Op::Parent => {
                r.finish().map_err(|_| 22)?;
                let (p, n) = self.parent(req.node)?;
                let mut b = vec![0; 10 + n.len()];
                let mut w = Writer::new(&mut b);
                w.u64(p).map_err(|_| 22)?;
                w.name(n.as_bytes()).map_err(|_| 22)?;
                Ok(b)
            }
            Op::Setattr => {
                if req.payload.len() == SetTimes::SIZE {
                    let times = SetTimes::decode(req.payload).map_err(|_| 22)?;
                    return attr(self.setattr(req.node, None, Some(times), now)?);
                }
                let size = Some(r.u64().map_err(|_| 22)?);
                let handle = if req.payload.len() == 8 { None } else { Some(r.u64().map_err(|_| 22)?) };
                r.finish().map_err(|_| 22)?;
                attr(match handle {
                    Some(handle) => self.held_attr(req.node, handle, size, now)?,
                    None => self.setattr(req.node, size, None, now)?,
                })
            }
            Op::Create => {
                let _mode = r.u32().map_err(|_| 22)?;
                let flags = r.u32().map_err(|_| 22)?;
                let n = name(&mut r)?;
                r.finish().map_err(|_| 22)?;
                let (a, handle) = self.create(req.node, n, flags, now)?;
                let mut b = attr(a)?;
                b.extend_from_slice(&handle.to_le_bytes());
                Ok(b)
            }
            Op::Mkdir => {
                let _mode = r.u32().map_err(|_| 22)?;
                let n = name(&mut r)?;
                r.finish().map_err(|_| 22)?;
                attr(self.mkdir(req.node, n, now)?)
            }
            Op::Open => {
                let flags = r.u32().map_err(|_| 22)?;
                r.finish().map_err(|_| 22)?;
                Ok(self.open(req.node, flags)?.to_le_bytes().to_vec())
            }
            Op::Read => {
                let h = r.u64().map_err(|_| 22)?;
                let off = r.u64().map_err(|_| 22)?;
                let len = r.u32().map_err(|_| 22)? as usize;
                r.finish().map_err(|_| 22)?;
                if len > MAX_DATA {
                    return Err(22);
                }
                self.read(h, off, len)
            }
            Op::Write => {
                let h = r.u64().map_err(|_| 22)?;
                let off = r.u64().map_err(|_| 22)?;
                let data = r.rest();
                Ok((self.write(h, off, data)? as u32).to_le_bytes().to_vec())
            }
            Op::Readdir => {
                let cookie = r.u64().map_err(|_| 22)?;
                r.finish().map_err(|_| 22)?;
                // The page and the files that it asks for are one request to
                // the kernel, which waits for it as long as for any other.
                self.until = Some(Instant::now() + OPERATION_TIMEOUT);
                let page = self.listing(req.node, cookie, now);
                self.until = None;
                page
            }
            Op::Unlink | Op::Rmdir => {
                let n = name(&mut r)?;
                r.finish().map_err(|_| 22)?;
                if req.op == Op::Unlink {
                    self.unlink(req.node, n)?
                } else {
                    self.rmdir(req.node, n)?
                }
                Ok(vec![])
            }
            Op::Rename | Op::RenameNew => {
                let p = r.u64().map_err(|_| 22)?;
                let from = name(&mut r)?;
                let to = name(&mut r)?;
                r.finish().map_err(|_| 22)?;
                if req.op == Op::Rename {
                    self.rename(req.node, from, p, to)?
                } else {
                    self.rename_new(req.node, from, p, to)?
                }
                Ok(vec![])
            }
            Op::Fsync | Op::Release => {
                let h = r.u64().map_err(|_| 22)?;
                r.finish().map_err(|_| 22)?;
                if req.op == Op::Fsync {
                    self.fsync(h)?
                } else {
                    self.release(h)?
                }
                Ok(vec![])
            }
            Op::Statfs => {
                r.finish().map_err(|_| 22)?;
                let s = self.statfs(req.node)?;
                let mut b = vec![0; 56];
                let mut w = Writer::new(&mut b);
                for n in [
                    s.bsize, s.blocks, s.bfree, s.bavail, s.files, s.ffree, s.namelen,
                ] {
                    w.u64(n).map_err(|_| 22)?;
                }
                Ok(b)
            }
        }
    }
}

impl<B: Backend> Namespace<B> {
    /// The entries after `cookie`. When many names have another file than
    /// before, the page ends after half of the time, and the next one goes on.
    fn listing(&mut self, parent: u64, cookie: u64, now: u64) -> Result<Vec<u8>, i32> {
        let late = Instant::now() + OPERATION_TIMEOUT / 2;
        let entries = self.directory_page(parent, cookie)?;
        let mut b = vec![0; MAX_DATA];
        let mut w = Writer::new(&mut b);
        for (i, e) in entries.iter().enumerate() {
            // An empty page would be the end of the directory.
            let Some(node) = self.listed(parent, e, (i > 0).then_some(late), now)? else { break };
            let mode = if e.attributes & 16 != 0 {
                ufs_abi::payload::S_IFDIR | 0o755
            } else {
                ufs_abi::payload::S_IFREG | 0o644
            };
            w.u64(cookie + i as u64 + 1).map_err(|_| 22)?;
            w.u64(node).map_err(|_| 22)?;
            w.u32(mode).map_err(|_| 22)?;
            w.name(e.name.as_bytes()).map_err(|_| 22)?;
        }
        let n = w.len();
        b.truncate(n);
        Ok(b)
    }
    fn directory_page(&mut self, node: u64, cookie: u64) -> Result<Vec<libsmb::msg::DirectoryEntry>, i32> {
        let path = self.path(node)?.to_owned();
        let at = usize::try_from(cookie).map_err(|_| 22)?;
        self.operation(|s| {
            if cookie == 0 {
                if let Some(old) = s.scans.remove(&node).and_then(|scan| scan.id) {
                    s.backend.close(old)?;
                }
                let id = s.backend.open(&path, libsmb::msg::access_mask::LIST_DIRECTORY,
                    libsmb::msg::CreateDisposition::Open, libsmb::msg::create_options::DIRECTORY_FILE)?;
                s.scans.insert(node, crate::DirectoryScan { id: Some(id), first: true, entries: Vec::new() });
            }
            let scan = s.scans.get_mut(&node).ok_or(0xffff_fffdu32)?;
            if at > scan.entries.len() { return Err(0xc000_000d); }
            while at == scan.entries.len() {
                let Some(id) = scan.id else { break; };
                let batch = s.backend.list_batch(id, scan.first)?;
                scan.first = false;
                if batch.is_empty() {
                    scan.id = None;
                    s.backend.close(id)?;
                    break;
                }
                // Unrepresentable names do not prevent listing their siblings.
                scan.entries.extend(batch.into_iter().filter(|e| crate::validate(&e.name).is_ok()));
            }
            let mut size = 0;
            Ok(scan.entries[at..].iter().take_while(|e| {
                size += 22 + e.name.len();
                size <= MAX_DATA
            }).cloned().collect())
        })
    }
}
