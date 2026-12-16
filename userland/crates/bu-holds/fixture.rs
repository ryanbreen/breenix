use bu_proc::Proc;
use std::{
    fs,
    os::unix::fs::{symlink, MetadataExt},
    path::PathBuf,
};
pub struct Fixture(pub Proc, pub PathBuf);
impl Fixture {
    pub fn new(name: &str) -> Self {
        let root = std::env::current_dir()
            .unwrap()
            .join(format!("target/{name}-{}", std::process::id()));
        fs::create_dir_all(root.parent().unwrap()).unwrap();
        fs::create_dir(&root).unwrap();
        let p = Proc::new(&root);
        let dir = p.process(27);
        fs::create_dir_all(dir.join("fd")).unwrap();
        fs::create_dir(dir.join("fdinfo")).unwrap();
        fs::create_dir(root.join("etc")).unwrap();
        fs::write(root.join("etc/passwd"), b"runner:x:13:13::/:/bin/sh\n").unwrap();
        fs::write(dir.join("status"), b"Uid:\t13 13 13 13\n").unwrap();
        fs::write(
            dir.join("stat"),
            b"27 (worker) S 1 27 27 0 0 0 0 0 0 0 0 0 0 0 0 0 1 0 412\n",
        )
        .unwrap();
        fs::write(dir.join("cmdline"), b"worker\0arg\xff\0").unwrap();
        let maps=b"1000-2000 r-xp 00000000 08:01 31 /a b/c\xff\n2000-4000 rw-p 00001000 00:00 0 [heap]\n";
        fs::write(dir.join("maps"), maps).unwrap();
        let mut smaps = Vec::new();
        for line in maps.split_inclusive(|b| *b == b'\n') {
            smaps.extend(line);
            smaps.extend(
                b"Rss: 4 kB\nShared_Dirty: 1 kB\nPrivate_Dirty: 2 kB\nPss: 3 kB\nVmFlags: rd mr\n",
            );
        }
        fs::write(dir.join("smaps"), smaps).unwrap();
        symlink(std::ffi::OsStr::new("unused"), dir.join("fd/2")).unwrap();
        let file = root.join("tree/sub/file");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, b"data").unwrap();
        symlink(&file, dir.join("fd/3")).unwrap();
        fs::write(
            dir.join("fdinfo/3"),
            format!(
                "pos:\t1\nflags:\t0100002\nmnt_id:\t4\nino:\t{}\n",
                file.metadata().unwrap().ino()
            ),
        )
        .unwrap();
        symlink("socket:[96]", dir.join("fd/5")).unwrap();
        Self(p, root)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.1).unwrap()
    }
}
