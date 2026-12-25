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

#[test]
fn the_log_socket_is_found_in_dev_and_no_two_links_share_an_inode() {
    assert_eq!(links::target("/dev/log").unwrap().unwrap(), b"/run/log");
    for (i, link) in links::LINKS.iter().enumerate() {
        assert!(links::LINKS[..i].iter().all(|other| other.1 != link.1 && other.0 != link.0));
    }
}
