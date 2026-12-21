//! macOS reports no shared memory, buffer, or reclaimable slab counter.
//! free refuses rather than printing a figure the host did not give.
#[cfg(target_os = "macos")]
#[test]
fn macos_refuses_counters_it_cannot_read() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_free"))
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    assert_eq!(err, "free: missing Shmem\n");
}
