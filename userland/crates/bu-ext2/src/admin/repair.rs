//! Offline classic ext2 operations. Keep image writes separate from inspection.
use super::*;
use std::fs::OpenOptions;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
mod debug;
mod image;
mod resize;
mod undo;

fn flag(p: &Parsed<'_>, name: &str) -> bool {
    p.options.iter().any(|o| o.name == name)
}
pub(super) fn run(
    name: &str,
    version_line: &str,
    args: &[OsString],
    out: &mut impl Write,
) -> Result<()> {
    let (usage,flags,values)=match name {
        "debugfs"=>("[-w] [-R REQUEST | -f SCRIPT] [-z LOG] IMAGE\nInspect inodes and directories, or edit image metadata with -w.","Vwcn","bRfz"),
        "resize2fs"=>("[-fFpMP] [-S STRIDE] [-z LOG] IMAGE [BLOCKS]\nResize an offline filesystem or estimate its minimum with -P.","fFpMP","Sz"),
        "e2image"=>("[-r [-a] [-cnp]] IMAGE DEST\nSave compact metadata, a sparse raw image (-r), or allocated blocks (-ra).","rafcnp","B"),
        "e2undo"=>("[-fnv] [-o OFFSET] [-z LOG] UNDO IMAGE\nCheck and replay a saved set of blocks. Use -n to check only.","fnv","oz"),
        _=>return Err(bad())
    };
    if args
        .first()
        .is_some_and(|a| a == "--help" || name == "e2undo" && a == "-h")
    {
        return writeln!(out, "Usage: {name} {usage}");
    }
    if !matches!(name, "e2undo" | "debugfs") {
        writeln!(io::stderr(), "{name} {VERSION}")?;
    }
    let short = |keys: &'static str, arg: Arg| {
        keys.char_indices()
            .map(move |(i, c)| Spec::new(&keys[i..i + 1], Some(c), arg))
    };
    let specs: Vec<_> = short(flags, Arg::Flag)
        .chain(short(values, Arg::Required))
        .collect();
    let p = bu_opt::getopt_native(&specs, args)
        .map_err(|_| Error::other("invalid or unsupported option"))?;
    if name == "debugfs" {
        if flag(&p, "V") {
            return writeln!(
                io::stderr(),
                "{version_line}\nUsing EXT2FS Library version 1.47.2"
            );
        }
        writeln!(io::stderr(), "{name} {VERSION}")?;
    }
    if name == "e2undo" {
        return undo::replay(&p, out);
    }
    let path = *p
        .operands
        .first()
        .ok_or_else(|| Error::other("expected an image"))?;
    let modify = flag(&p, "w") && !flag(&p, "c") || name == "resize2fs" && !flag(&p, "P");
    let mut f = if modify {
        bu_probe::image(Path::new(path), true)?
    } else {
        File::open(path)?
    };
    let mut disk = Disk::load(&mut f)?;
    if value(&p, "b")
        .or_else(|| value(&p, "B"))
        .map(number)
        .transpose()?
        .is_some_and(|n| n != disk.size)
    {
        return Err(bad());
    }
    match name {
        "debugfs" if p.operands.len() == 1 => debug::run(&mut disk, &mut f, &p, out),
        "resize2fs" if p.operands.len() <= 2 => resize::run(&mut disk, &mut f, &p, out),
        "e2image" if p.operands.len() == 2 => image::run(&disk, &mut f, &p, out),
        _ => Err(Error::other("wrong number of operands")),
    }
}

// Open without truncation until the actual descriptor has been checked for aliases.
fn destination(src: &File, path: &OsStr) -> Result<File> {
    let dest = match OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            bu_probe::image(Path::new(path), true)?
        }
        other => other?,
    };
    let a = src.metadata()?;
    let b = dest.metadata()?;
    if (a.dev(), a.ino()) == (b.dev(), b.ino()) {
        return Err(Error::other("input and output are the same file"));
    }
    Ok(dest)
}
impl Disk {
    fn inode_bytes(&self) -> usize {
        if long(&self.sb, 76) == 0 {
            128
        } else {
            word(&self.sb, 88)
        }
    }
    fn inode_offset(&self, f: &mut File, n: usize) -> Result<usize> {
        if n == 0 || n > long(&self.sb, 0) {
            return Err(bad());
        }
        let d = self.descriptor(f, (n - 1) / self.ipg)?;
        Ok(long(&d, 8) * self.size + ((n - 1) % self.ipg) * self.inode_bytes())
    }
    fn inode(&self, f: &mut File, n: usize) -> Result<Vec<u8>> {
        let pos = self.inode_offset(f, n)?;
        read(f, pos, self.inode_bytes())
    }
    fn block(&self, f: &mut File, n: usize) -> Result<Vec<u8>> {
        if n >= self.blocks {
            return Err(bad());
        }
        read(f, n * self.size, self.size)
    }
}
