#!/usr/bin/env python3
"""Exercise production byte components and getcwd with explicit directory-frame shims."""
from pathlib import Path
import subprocess
import tempfile
ROOT = Path(__file__).resolve().parents[1]
harness = r'''
extern crate alloc;
use std::borrow::Cow;
#[path = "@ROOT@/kernel/src/syscall/errno.rs"]
pub mod errno;
mod syscall { pub use crate::errno; }
#[path = "@ROOT@/kernel/src/fs/path_bytes.rs"]
#[allow(dead_code)] // This fixture uses the pathname entry points, not the readlink entry point.
mod path_bytes;
use path_bytes::{Frame, push_components, relative_path, text_path};

fn frame(name: Cow<'_, [u8]>, node: u64) -> Frame<'_, u64, ()> {
    Frame { name, node, pin: () }
}
fn jail() -> Frame<'static, u64, ()> { frame(Cow::Borrowed(b"jail"), 2) }
#[test]
fn non_utf8_components_and_cwd_remain_exact() {
    let mut pending = vec![];
    push_components(&mut pending, b"/jail/child\xff").unwrap();
    assert_eq!(pending.pop().unwrap().as_ref(), b"jail");
    let name = pending.pop().unwrap();
    assert_eq!(name.as_ref(), b"child\xff");
    let dir = [jail(), frame(name, 3)];
    assert_eq!(relative_path(&dir, &[jail()]).unwrap(), b"/child\xff");
    let Frame { pin: (), .. } = dir[0];
}
#[test]
fn cwd_outside_root_returns_enoent() {
    assert_eq!(relative_path(&[], &[jail()]).unwrap_err(), 2);
    let other = [frame(Cow::Borrowed(b"other"), 4)];
    assert_eq!(relative_path(&other, &[jail()]).unwrap_err(), 2);
    // A same-spelled directory with a different inode is also outside.
    let different = [frame(Cow::Borrowed(b"jail"), 5)];
    assert_eq!(relative_path(&different, &[jail()]).unwrap_err(), 2);
}
#[test]
fn text_paths_keep_an_inode_lookup_and_refuse_a_name_they_cannot_give() {
    assert_eq!(text_path(b"/bin/child".to_vec(), true).unwrap(), "/bin/child");
    // open and stat of /proc/self/exe act on the inode its target names.
    assert_eq!(text_path(b"/bin/child\xff".to_vec(), false).unwrap(), "/bin/child\u{fffd}");
    assert_eq!(text_path(b"/d\xff\xfe/x".to_vec(), false).unwrap(), "/d\u{fffd}\u{fffd}/x");
    // An entry named through a non-UTF-8 directory keeps its exact final name.
    assert_eq!(text_path(b"/d\xff/new".to_vec(), true).unwrap(), "/d\u{fffd}/new");
    assert_eq!(text_path(b"/bin/child\xff".to_vec(), true).unwrap_err(), 22);
}
#[test]
fn component_limit_remains_enametoolong() {
    assert_eq!(push_components(&mut vec![], &vec![0xff; 256]).unwrap_err(), 36);
    assert!(push_components(&mut vec![], &vec![0xff; 255]).is_ok());
}
'''
with tempfile.TemporaryDirectory(prefix="breenix-namei-path-") as tmp:
    test = Path(tmp) / "tests.rs"
    test.write_text(harness.replace("@ROOT@", str(ROOT)))
    binary = Path(tmp) / "tests"
    subprocess.run(["rustc", "--edition=2021", "--test", "-Dwarnings",
                    str(test), "-o", str(binary)], cwd=ROOT, check=True)
    subprocess.run([str(binary), "--test-threads=8"], check=True)
