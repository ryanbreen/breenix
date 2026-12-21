#[test]
fn mount_options_preserve_native_fields_and_obey_both_read_only_bits() {
    let rows = bu_mount::parse(
        b"9 1 0:5 / /a\\040\xff rw,noexec shared:4 master:6 - tmpfs label ro,size=8k\n",
        true,
    )
    .unwrap();
    let m = &rows[0];
    assert_eq!(m.target.as_encoded_bytes(), b"/a \xff");
    assert_eq!(m.options.as_encoded_bytes(), b"ro,noexec,size=8k");
    assert_eq!(m.propagation, "shared,slave");
}

/// getmntinfo(3) names no root within the mounted file system, so the
/// macOS and FreeBSD rows leave it unknown instead of claiming "/".
#[cfg(not(any(target_os = "breenix", target_os = "linux")))]
#[test]
fn host_mount_table_leaves_the_unreported_root_empty() {
    let rows = bu_mount::mounts().unwrap();
    assert!(!rows.is_empty());
    for m in &rows {
        assert_eq!(m.root.as_encoded_bytes(), b"", "{:?}", m.target);
    }
}
