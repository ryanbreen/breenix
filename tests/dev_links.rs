extern crate alloc;
#[path = "../kernel/src/fs/devfs/links.rs"]
mod links;

#[test]
fn descriptor_links_are_exact_and_relative_to_the_caller() {
    for (path, target) in [("/dev/fd", "/proc/self/fd"), ("/dev/stdin", "/proc/self/fd/0"),
                           ("/dev/stdout", "/proc/self/fd/1"), ("/dev/stderr", "/proc/self/fd/2")] {
        assert_eq!(links::target(path).unwrap().unwrap(), target.as_bytes());
    }
    assert!(links::target("/dev/fdextra").is_none());
}
