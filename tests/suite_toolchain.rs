#[path = "../userspace/programs/src/suite_support/busybox_record.rs"]
mod busybox_record;
#[path = "../userspace/programs/src/suite_support/under_test.rs"]
mod under_test;

use std::{fs, path::Path};
use std::os::unix::fs::{MetadataExt, PermissionsExt};

#[test]
fn bundle_make_inherits_the_suite_process_group() {
    let source = include_str!("../userspace/programs/src/suite_toolchain.rs");
    let (_, after_signature) = source.split_once("fn bundle_command(").unwrap();
    let (body, _) = after_signature.split_once("\n}\n").unwrap();
    assert!(body.contains(r#".env("BMAKE_INHERIT_PROCESS_GROUP", "1")"#));
}

#[test]
fn busybox_chain_writes_under_test_record() {
    let root = std::env::temp_dir().join(format!("suite-toolchain-record-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let result = (|| {
        let record = root.join(std::path::Path::new(under_test::RECORD).file_name().unwrap());
        let output = root.join("run");
        fs::create_dir(&output).unwrap();
        let binary = output.join("busybox.elf");
        assert!(busybox_record::publish(&record, &binary, &["ash", "echo", "sh"]).is_err());
        assert!(!record.exists());
        fs::write(&binary, b"fresh link").unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
        busybox_record::publish(&record, &binary, &["ash", "echo", "sh"])?;
        for suite in [under_test::Suite::Libc, under_test::Suite::Utilities] {
            let paths = under_test::Paths::load(&record, suite)?;
            assert!(paths.selected);
            let inode = fs::metadata(&binary).unwrap().ino();
            assert_eq!(fs::metadata(paths.busybox.as_ref()).unwrap().ino(), inode);
            assert_eq!(fs::metadata(paths.sh.as_ref()).unwrap().ino(), inode);
            assert_eq!(fs::metadata(output.join("bin/echo")).unwrap().ino(), inode);
            assert_eq!(paths.path.as_ref(), output.join("bin").to_str().unwrap());
        }
        Ok::<_, String>(())
    })();
    fs::remove_dir_all(root).unwrap();
    result.unwrap();
}

#[test]
fn staged_consumers_require_record_and_prefer_new_applets() {
    let root = std::env::temp_dir().join(format!("suite-toolchain-consumers-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let result = (|| {
        let record = root.join("busybox-under-test");
        let fixture = root.join(Path::new(under_test::FIXTURE).file_name().unwrap());
        let output = root.join("run");
        fs::create_dir(&output).unwrap();
        let binary = output.join("busybox.elf");
        fs::write(&binary, b"fresh link").unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
        for suite in [under_test::Suite::Libc, under_test::Suite::Utilities] {
            assert!(!under_test::Paths::load_for_fixture(&record, &fixture, suite)?.selected);
        }
        fs::write(&fixture, b"staged driver").unwrap();
        for suite in [under_test::Suite::Libc, under_test::Suite::Utilities] {
            let error = under_test::Paths::load_for_fixture(&record, &fixture, suite).unwrap_err();
            assert!(error.contains(record.to_str().unwrap()), "{error}");
        }
        busybox_record::publish(&record, &binary, &["ash", "echo", "sh"])?;
        let libc = under_test::Paths::load_for_fixture(&record, &fixture, under_test::Suite::Libc)?;
        let utilities = under_test::Paths::load_for_fixture(&record, &fixture, under_test::Suite::Utilities)?;
        let bin = output.join("bin");
        assert_eq!(Path::new(libc.path.as_ref()), bin);
        assert_eq!(utilities.path.split(':').collect::<Vec<_>>(), [bin.to_str().unwrap(), "/bin", "/usr/bin"]);
        assert_eq!(fs::metadata(bin.join("echo")).unwrap().ino(), fs::metadata(binary).unwrap().ino());
        Ok::<_, String>(())
    })();
    fs::remove_dir_all(root).unwrap();
    result.unwrap();
}

// R240 boot 20261211T225032Z-metal: toolchain/kernel-assembly left the
// BusyBox build tree on its mounted scratch, so the mount's cached file
// pages (page_cache 477 to 8,945) and its kernel heap (live bytes 10.9 MB
// to 39.9 MB) were still held at the after reading. The scratch stays
// mounted for the suites that read the record published on it, and only
// when one of them runs after toolchain in the same sequence.
#[test]
fn the_busybox_scratch_stays_mounted_only_for_a_later_consumer() {
    let ids = |list: &str| list.split(',').map(String::from).collect::<Vec<_>>();
    assert!(!busybox_record::consumed_after(&ids("toolchain,processes,signals,time"), 0));
    assert!(!busybox_record::consumed_after(&ids("toolchain"), 0));
    assert!(!busybox_record::consumed_after(&ids("libc,utilities,toolchain"), 2));
    assert!(busybox_record::consumed_after(&ids("toolchain,libc,utilities"), 0));
    assert!(busybox_record::consumed_after(&ids("toolchain,processes,utilities"), 0));
}

#[test]
fn the_toolchain_suite_releases_its_scratch_before_the_after_reading() {
    let toolchain = include_str!("../userspace/programs/src/suite_toolchain.rs");
    let body = |name: &str| {
        let (_, rest) = toolchain.split_once(&format!("fn {name}(")).unwrap();
        rest.split_once("\n}\n").unwrap().0.to_string()
    };
    // Only a later consumer's sequence mounts the scratch before the suite runs:
    // the baseline then records it as a mount point, and the reset before libc
    // or utilities keeps its contents.
    let main = body("main");
    assert!(main.contains("busybox_record::consumed_after("), "{main}");
    assert!(main.contains("BUSYBOX_SCRATCH.set(busybox_mount())"), "{main}");
    // Otherwise the suite's setup mounts it, after the baseline and the before
    // reading, and the teardown unmounts it before the after reading, so the
    // mount falls in neither reading (DEV-357(4)(a); mounted before the before
    // reading at 663a8f790, its heap freed at the unmount offset retention
    // elsewhere). The two large blocks the first mount kept in R240 boot
    // 20261212T025243Z-metal (1,769,472 bytes, toolchain 468 pages counted)
    // were the path cache's sets, which the boot now allocates.
    assert!(toolchain.contains(".with_setup(prepare_busybox_scratch)"));
    assert!(body("prepare_busybox_scratch").contains("busybox_scratch()"));
    let scratch = body("busybox_scratch");
    assert!(scratch.contains("BUSYBOX_SCRATCH.get_or_init(busybox_mount)"), "{scratch}");
    assert!(body("busybox_driver").contains("busybox_scratch()"));
    // The teardown unmounts it and leaves it unmounted. R240 boot
    // 20261212T015903Z-metal mounted the same device again: the kernel heap's
    // live bytes then grew 151 to 497 kB in 3 of 3 later suites (slab classes
    // 48 and 112 in each, as the mount's state did in toolchain itself in boot
    // 20261211T225032Z-metal), and processes and time failed memory.
    assert!(toolchain.contains(".with_teardown(release_busybox_scratch)"));
    let release = body("release_busybox_scratch");
    assert!(release.contains("busybox_record::consumed_after("), "{release}");
    // The teardown unmounts only the scratch this process mounted (the setup,
    // in the parent, before the cases fork): a filesystem someone else
    // mounted at the path stays (the review of 663a8f790). A case may have
    // unmounted it since, so it asks the filesystem too.
    let owned = release.find("matches!(BUSYBOX_SCRATCH.get(), Some(Ok(())))")
        .expect("the teardown checks that this process mounted the scratch");
    let unmount = release.find("umount2(BUSYBOX_MOUNT").unwrap();
    assert!(owned < unmount, "{release}");
    assert!(release.contains("busybox_scratch_mounted()"), "{release}");
    assert!(body("busybox_scratch_mounted").contains(".dev()"));
    assert!(release.contains("umount2(BUSYBOX_MOUNT"), "the teardown unmounts the scratch: {release}");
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
