// The simulator compiles the kernel's shared BreenFS, VFS and block-cache
// source with the host stand-ins that source selects under `cfg(test)` (no
// kthreads, no wait queues, std condition variables). It is a binary, not a
// test harness, so `cfg(test)` is set here rather than by `--test`; the
// `#[test]` functions in that source are not compiled.
//
// The VFS stand-ins are tools/vfs-host-tests's own, so its build script writes
// the OUT_DIR files they include.
mod vfs_host_tests {
    include!("../vfs-host-tests/build.rs");
    pub fn generate() {
        main();
    }
}

fn main() {
    println!("cargo:rustc-cfg=test");
    println!("cargo:rustc-cfg=breenfs_sim");
    vfs_host_tests::generate();
}
