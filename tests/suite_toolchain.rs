#[path = "../userspace/programs/src/suite_support/scratch_mount.rs"]
mod scratch_mount;
#[path = "../userspace/programs/src/suite_support/line_diff.rs"]
mod line_diff;

// The review of the c-workload change, Major 5: a self-test output that
// lacks only its final newline compared equal line by line, and the
// comparison padded both sides with empty lines, so its search did not end. A byte
// outside UTF-8 must also show as itself, not as a replacement character.
#[test]
fn the_selftest_diagnostic_names_the_first_differing_line() {
    use line_diff::first_difference;
    assert_eq!(first_difference(b"a\nb\n", b"a\nb\n"), None);
    // "a\nb" splits into a and b; "a\nb\n" into a, b, and the empty piece after the newline.
    assert_eq!(first_difference(b"a\nb", b"a\nb\n"), Some((3, None, Some(&b""[..]))));
    assert_eq!(first_difference(b"a\n", b"a\nb\n"), Some((2, Some(&b""[..]), Some(&b"b"[..]))));
    assert_eq!(first_difference(b"a\nb\n", b"a\n"), Some((2, Some(&b"b"[..]), Some(&b""[..]))));
    assert_eq!(first_difference(b"x\xfe\n", b"x\xff\n"), Some((1, Some(&b"x\xfe"[..]), Some(&b"x\xff"[..]))));
}

#[test]
fn bundle_make_inherits_the_suite_process_group() {
    let source = include_str!("../userspace/programs/src/suite_toolchain.rs");
    let (_, after_signature) = source.split_once("fn bundle_command(").unwrap();
    let (body, _) = after_signature.split_once("\n}\n").unwrap();
    assert!(body.contains(r#".env("BMAKE_INHERIT_PROCESS_GROUP", "1")"#));
}

// The review of a3160cb0c: after the last workload case a root session
// unmounts the suite's scratch and mounts a second BreenFS volume at the
// same path. Mount ids only grow (`MountTable::allocate_id`) and st_dev is
// the mount id plus one (kernel/src/syscall/fs.rs `fill_node_stat`), so the
// replacement reports a device other than the suite's mount's, and the
// teardown leaves it mounted.
#[test]
fn the_teardown_unmounts_only_the_mount_it_made() {
    const PARENT: u64 = 1;
    // The suite's own mount, still in place: it goes.
    assert!(scratch_mount::owns_mount(Some(41), 41, PARENT));
    // Replaced by someone else's mount (st_dev 42): it stays.
    assert!(!scratch_mount::owns_mount(Some(41), 42, PARENT));
    // Unmounted since (the path reports its parent's device), or no mount made here.
    assert!(!scratch_mount::owns_mount(Some(41), PARENT, PARENT));
    assert!(!scratch_mount::owns_mount(None, 42, PARENT));
}

#[test]
fn the_toolchain_suite_releases_its_scratch_before_the_after_reading() {
    let toolchain = include_str!("../userspace/programs/src/suite_toolchain.rs");
    let body = |name: &str| {
        let (_, rest) = toolchain.split_once(&format!("fn {name}(")).unwrap();
        rest.split_once("\n}\n").unwrap().0.to_string()
    };
    // No later suite consumes the scratch, so main does not mount it.
    let main = body("main");
    assert!(!main.contains("WORKLOAD_SCRATCH"), "{main}");
    // The suite's setup mounts it, after the baseline and the before
    // reading, and the teardown unmounts it before the after reading, so the
    // mount falls in neither reading (DEV-357(4)(a); mounted before the before
    // reading at 663a8f790, its heap freed at the unmount offset retention
    // elsewhere). The two large blocks the first mount kept in R240 boot
    // 20261212T025243Z-metal (1,769,472 bytes, toolchain 468 pages counted)
    // were the path cache's sets, which the boot now allocates.
    assert!(toolchain.contains(".with_setup(prepare_workload_scratch)"));
    assert!(body("prepare_workload_scratch").contains("workload_scratch()"));
    let scratch = body("workload_scratch");
    assert!(scratch.contains("WORKLOAD_SCRATCH.get_or_init(workload_mount)"), "{scratch}");
    assert!(body("workload_sources").contains("workload_scratch()"));
    // The teardown unmounts it and leaves it unmounted. R240 boot
    // 20261212T015903Z-metal mounted the same device again: the kernel heap's
    // live bytes then grew 151 to 497 kB in 3 of 3 later suites (slab classes
    // 48 and 112 in each, as the mount's state did in toolchain itself in boot
    // 20261211T225032Z-metal), and processes and time failed memory.
    assert!(toolchain.contains(".with_teardown(release_workload_scratch)"));
    let release = body("release_workload_scratch");
    // The teardown unmounts only the mount this process made (the setup, in
    // the parent, before the cases fork), by the device that mount reported:
    // a filesystem someone else mounted at the path, before or in its place
    // since, stays (the reviews of 663a8f790 and a3160cb0c;
    // `the_teardown_unmounts_only_the_mount_it_made` drives the decision).
    let owned = release.find("workload_scratch_mounted()")
        .expect("the teardown checks that the mount at the path is the one this process made");
    let unmount = release.find("umount2(WORKLOAD_MOUNT").unwrap();
    assert!(owned < unmount, "{release}");
    let mounted = body("workload_scratch_mounted");
    assert!(mounted.contains("WORKLOAD_SCRATCH.get()") && mounted.contains("scratch_mount::owns_mount("), "{mounted}");
    // The mount records its device; a mount whose device cannot be read is
    // undone at once, since the teardown could not tell it is the suite's.
    let mount = body("workload_mount");
    let recorded = mount.find("Ok(mount) => Ok(mount.dev())").expect("the mount records its device");
    let undone = mount[recorded..].find("Err(error) =>").map(|at| &mount[recorded + at..])
        .expect("a mount without a device is handled");
    assert!(undone.contains("umount2(WORKLOAD_MOUNT"), "a mount without a device stays mounted: {mount}");
    assert!(release.contains("umount2(WORKLOAD_MOUNT"), "the teardown unmounts the scratch: {release}");
    assert!(!release.contains("sysfs::mount("), "the teardown mounts the scratch again: {release}");
    // A recorded mount point no longer mounted is a changed path, so the
    // teardown leaves a scratch that was mounted at the baseline in place.
    let sequence = include_str!("../libs/libbreenix/src/suite_sequence.rs");
    assert!(sequence.contains("Entry { kind: 'm', ..describe(Path::new(path), meta) }"));
    let runner = include_str!("../libs/libbreenix/src/suite.rs");
    let prepare = runner.find("sequence::prepare(ids, *index, total)").unwrap();
    let before = runner.find("memory_sample(self.id, \"before\"").unwrap();
    let setup = runner.find("if let Some(prepare) = setup {").expect("the runner calls the suite's setup");
    let first_case = runner.find("let mut done = 0;").unwrap();
    assert!(prepare < before && before < setup && setup < first_case,
        "the setup runs after the baseline or reset and the before reading, before the first case");
    let teardown = runner.find("if let Some(teardown) = self.teardown").expect("the runner calls the suite's teardown");
    let done = runner.find("\"SUITE {} DONE passed={} failed={}").unwrap();
    let after = runner.find("memory_sample(self.id, \"after\"").unwrap();
    assert!(prepare < before, "the baseline or reset comes before the before reading");
    assert!(teardown < done && done < after, "the teardown runs after the last case and before DONE and the after reading");
}
