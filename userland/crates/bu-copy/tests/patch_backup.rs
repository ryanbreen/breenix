use bu_copy::Backup;
use std::path::Path;
#[test]
fn patch_suffix_stays_next_to_target() {
    assert_eq!(
        Backup::Simple(".orig".into())
            .name(Path::new("dir/file"))
            .unwrap()
            .unwrap(),
        Path::new("dir/file.orig")
    );
}
