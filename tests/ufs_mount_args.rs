#[path = "../kernel/src/fs/ufs/args.rs"]
mod args;

#[test]
fn mount_data_is_one_native_fd() {
    assert_eq!(args::parse(b"ufs", &7u32.to_ne_bytes()), Ok(7));
    assert_eq!(args::parse(b"ufs", &i32::MAX.to_ne_bytes()), Ok(i32::MAX));
    for data in [&b""[..], &b"fd=7"[..3], &b"fd=7\0"[..]] {
        assert_eq!(args::parse(b"ufs", data), Err(22));
    }
    assert_eq!(args::parse(b"ufs", &u32::MAX.to_ne_bytes()), Err(9));
    assert_eq!(args::parse(b"ext2", &7u32.to_ne_bytes()), Err(22));
}
