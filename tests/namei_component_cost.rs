extern crate alloc;

#[path = "../kernel/src/syscall/errno.rs"]
pub mod errno;
mod syscall {
    pub(crate) use crate::errno;
}
mod fs {
    pub mod vfs {
        pub mod names {
            pub const PATH_MAX: usize = 4096;
        }
    }
}

// The isolated host check uses the resolver's parser.
#[allow(dead_code)]
#[path = "../kernel/src/fs/path_bytes.rs"]
mod path_bytes;
use errno::{EINVAL, ENAMETOOLONG};
use path_bytes::{text_path, Names, Pending};

#[test]
fn initial_components_require_no_name_copies() {
    let path = b"/etc/breenix/test-ssh/home/bbench/data/r/s/0000/artifact-0000.o";
    let mut pending = Pending::new(path);
    let mut names = 0;
    for source in path.split(|byte| *byte == b'/').filter(|name| !name.is_empty()) {
        let name = pending.pop().unwrap().unwrap();
        assert_eq!(&name[..], source);
        assert_eq!(name.as_ptr(), source.as_ptr(), "the input pathname already owns every name");
        names += 1;
    }
    assert_eq!(names, 10);
    assert!(pending.is_empty() && pending.pop().unwrap().is_none());
}

#[test]
fn symlink_components_precede_the_original_suffix() {
    let mut pending = Pending::new(b"link/../file//");
    assert_eq!(&pending.pop().unwrap().unwrap()[..], b"link");
    pending.follow(b"//dir//\xff/inner//".to_vec()).unwrap();
    let mut found = Vec::new();
    while let Some(name) = pending.pop().unwrap() {
        let link = *name == *b"inner";
        found.push(name.into_owned());
        if link {
            // A link at the end of another one, and one that leads to the root alone.
            pending.follow(b"x/y".to_vec()).unwrap();
            pending.follow(b"//".to_vec()).unwrap();
        }
    }
    assert_eq!(found, [&b"dir"[..], b"\xff", b"inner", b"x", b"y", b"..", b"file"]);
}

#[test]
fn the_only_name_left_is_known() {
    let mut pending = Pending::new(b"/a//b//");
    assert_eq!(pending.only(), None);
    pending.pop().unwrap();
    assert_eq!(pending.only(), Some(&b"b"[..]));
    pending.follow(b"c/".to_vec()).unwrap();
    assert_eq!(pending.only(), None);
    pending.pop().unwrap();
    pending.pop().unwrap();
    assert_eq!(pending.only(), None);
    pending.follow(b"/c/".to_vec()).unwrap();
    assert_eq!(pending.only(), Some(&b"c"[..]));
}

#[test]
fn a_whole_pathname_has_a_limit() {
    let path = |names: &[&[u8]]| {
        let mut all = Names::default();
        names.iter().rev().try_for_each(|name| all.push(name))?;
        all.path()
    };
    assert_eq!(path(&[]).unwrap(), b"/");
    assert_eq!(path(&[b"jail", b"child\xff"]).unwrap(), b"/jail/child\xff");
    let long = [b'n'; 255];
    let mut names = vec![&long[..]; 15];
    names.push(&long[..254]);
    assert_eq!(path(&names).unwrap().len(), 4095, "with its NUL, PATH_MAX");
    names[15] = &long;
    assert_eq!(path(&names), Err(ENAMETOOLONG as u64));
}

#[test]
fn text_paths_keep_an_inode_lookup_and_refuse_a_name_they_cannot_give() {
    assert_eq!(text_path(b"/bin/child".to_vec(), true).unwrap(), "/bin/child");
    // open and stat of /proc/self/exe act on the inode its target names.
    assert_eq!(text_path(b"/bin/child\xff".to_vec(), false).unwrap(), "/bin/child\u{fffd}");
    assert_eq!(text_path(b"/d\xff\xfe/x".to_vec(), false).unwrap(), "/d\u{fffd}\u{fffd}/x");
    // An entry named through a non-UTF-8 directory keeps its exact final name.
    assert_eq!(text_path(b"/d\xff/new".to_vec(), true).unwrap(), "/d\u{fffd}/new");
    assert_eq!(text_path(b"/bin/child\xff".to_vec(), true).unwrap_err(), EINVAL as u64);
}
