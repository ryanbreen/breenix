extern crate alloc;

#[path = "../kernel/src/syscall/errno.rs"]
pub mod errno;
mod syscall {
    pub(crate) use crate::errno;
}

// The isolated host check uses the resolver's parser.
#[allow(dead_code)]
#[path = "../kernel/src/fs/path_bytes.rs"]
mod path_bytes;

#[test]
fn initial_components_require_no_name_copies() {
    let path = b"/etc/breenix/test-ssh/home/bbench/data/r/s/0000/artifact-0000.o";
    let mut pending = Vec::new();
    path_bytes::push_components(&mut pending, path).unwrap();
    assert_eq!(pending.len(), 10);
    let source_names = path
        .split(|byte| *byte == b'/')
        .filter(|name| !name.is_empty());
    let copies = pending
        .iter()
        .rev()
        .zip(source_names)
        .map(|(name, source)| {
            assert_eq!(&name[..], source);
            usize::from(name.as_ptr() != source.as_ptr())
        })
        .sum::<usize>();
    assert_eq!(copies, 0, "the input pathname already owns every name");
}

#[test]
fn symlink_components_outlive_the_target_and_precede_the_original_suffix() {
    let mut pending = Vec::new();
    path_bytes::push_components(&mut pending, b"link/../file").unwrap();
    assert_eq!(&pending.pop().unwrap()[..], b"link");
    {
        let target = b"dir//\xff".to_vec();
        path_bytes::push_link_components(&mut pending, &target).unwrap();
    }
    let mut stack = Vec::new();
    for name in [b"dir".as_slice(), b"\xff", b"..", b"file"] {
        let component = pending.pop().unwrap();
        assert_eq!(&component[..], name);
        if name == b".." {
            stack.pop().unwrap();
        } else {
            stack.push(path_bytes::Frame {
                name: component,
                node: (),
                pin: (),
            });
        }
    }
    assert!(pending.is_empty());
    assert_eq!(path_bytes::join(&stack).unwrap(), b"/dir/file");
}
