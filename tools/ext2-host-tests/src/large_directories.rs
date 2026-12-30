//! What a mount remembers of its large directories never hides a name or shows
//! one that is gone, whatever changes them.
use crate::ext2::{Ext2Fs, EXT2_ROOT_INO};
use crate::images::{disk, mount};
use crate::indexed::{check, e2fsprogs, folder};
use std::collections::BTreeMap;

fn lookup(fs: &Ext2Fs, dir: u32, name: &str) -> Option<u32> {
    fs.lookup_in_dir(&fs.read_inode(dir).unwrap(), name).unwrap()
}

#[test]
fn names_of_large_directories_are_found_and_only_those() {
    for block in ["1024", "2048", "4096"] {
        let folder = folder(&format!("large-directories-{block}"));
        let image = folder.join("image");
        let (status, said) = e2fsprogs("mke2fs", &["-q", "-F", "-t", "ext2", "-b", block, "-N", "4096", image.to_str().unwrap(), "32M"]);
        assert_eq!(status, 0, "{said}");
        let disk = disk(std::fs::read(&image).unwrap());
        let mut fs = mount(&disk).unwrap();
        // Three directories, so that a rename has two and each is left alone at times.
        let mut dirs: Vec<(u32, BTreeMap<String, u32>)> = (0..3)
            .map(|i| (fs.create_directory_in(EXT2_ROOT_INO, format!("d{i}"), 0o755, 0, 0).unwrap(), BTreeMap::new()))
            .collect();
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut random = |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 20) as usize % below
        };
        for step in 0..9000 {
            // The directories fill for a time, and then empty again.
            let fill = if step % 6000 < 4000 { 7 } else { 2 };
            let at = random(3);
            let name = format!("{:x}{}", random(1 << 20), "n".repeat(random(40)));
            let dir = dirs[at].0;
            let picked = {
                let names = &dirs[at].1;
                (!names.is_empty()).then(|| names.iter().nth(random(names.len())).map(|(name, ino)| (name.clone(), *ino)).unwrap())
            };
            assert_eq!(lookup(&fs, dir, &name), dirs[at].1.get(&name).copied(), "step {step}");
            if let Some((picked, ino)) = &picked {
                assert_eq!(lookup(&fs, dir, picked), Some(*ino), "step {step}");
            }
            if random(10) < fill {
                let made = match random(8) {
                    0 => fs.create_directory_in(dir, &name, 0o755, 0, 0),
                    1 => fs.create_symlink_in("target", dir, &name, 0, 0).map(|()| lookup(&fs, dir, &name).unwrap()),
                    _ => fs.create_node(dir, &name, 0o100644, 0, 0, 0),
                };
                let expected = dirs[at].1.contains_key(&name);
                assert_eq!(made.is_err(), expected, "step {step}: {made:?}");
                if let Ok(ino) = made { dirs[at].1.insert(name, ino); }
            } else if let Some((picked, ino)) = picked {
                let to = random(3);
                if random(3) == 0 && !dirs[to].1.contains_key(&name) {
                    let [from, into] = [dir, dirs[to].0].map(|dir| fs.pin_inode(dir).unwrap());
                    fs.rename(&from, &picked, &into, &name, false).unwrap();
                    dirs[to].1.insert(name, ino);
                } else if fs.read_inode(ino).unwrap().is_dir() {
                    fs.remove_directory_in(dir, &picked).unwrap();
                    fs.host_reclaim(ino);
                } else {
                    fs.unlink_in_dir(dir, &picked).unwrap();
                    fs.host_reclaim(ino);
                }
                dirs[at].1.remove(&picked);
            }
        }
        assert!(dirs.iter().any(|(_, names)| names.len() > 300));
        fs.sync().unwrap();
        let fresh = mount(&disk).unwrap();
        for (dir, names) in &dirs {
            for (name, ino) in names { assert_eq!(lookup(&fresh, *dir, name), Some(*ino)); }
        }
        let (status, said) = check(&image, &disk.bytes.lock().unwrap());
        assert_eq!(status, 0, "{said}");
        std::fs::remove_dir_all(folder).unwrap();
    }
}
