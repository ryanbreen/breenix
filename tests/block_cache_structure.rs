use std::{fs, path::PathBuf};

fn root() -> PathBuf {
    let source = PathBuf::from(file!());
    let source = if source.is_absolute() { source } else { std::env::current_dir().unwrap().join(source) };
    source.parent().unwrap().parent().unwrap().to_path_buf()
}

#[test]
fn ext2_uses_the_shared_cache() {
    let root = root();
    assert!(!root.join("kernel/src/fs/ext2/sector_cache.rs").exists());
    let ext2 = fs::read_to_string(root.join("kernel/src/fs/ext2/mod.rs")).unwrap();
    assert!(!ext2.contains("mod sector_cache"));
    let host = fs::read_to_string(root.join("tools/ext2-host-tests/src/ext2.rs")).unwrap();
    assert!(host.contains("kernel/src/block/cache.rs"));
    assert!(!host.contains("kernel/src/fs/ext2/sector_cache.rs"));
}

#[test]
fn cache_does_not_name_the_process_manager() {
    let cache = fs::read_to_string(root().join("kernel/src/block/cache.rs")).unwrap();
    assert!(!cache.contains("PROCESS_MANAGER"));
}

/// The frame allocator files a site's frames by its source file: the block
/// cache's buffers are reclaimable (`file_class` in memory/frame_allocator.rs).
/// That file must be the one whose frame request the buffers' frames come from,
/// or they are filed by owner as unmovable.
#[test]
fn the_block_cache_frame_site_is_the_reclaimable_file() {
    let root = root();
    let sites: Vec<String> = fs::read_dir(root.join("kernel/src/block")).unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| fs::read_to_string(path).is_ok_and(|text| text.contains("frame_allocator::alloc_pages(")))
        .map(|path| format!("block/{}", path.file_name().unwrap().to_str().unwrap()))
        .collect();
    assert_eq!(sites.len(), 1, "block-cache frame request sites: {sites:?}");
    let allocator = fs::read_to_string(root.join("kernel/src/memory/frame_allocator.rs")).unwrap();
    let class = &allocator[allocator.find("fn file_class(").unwrap()..];
    let class = &class[..class.find("\n}\n").unwrap()];
    assert!(class.contains(&format!("if file == \"{}\" {{\n        Mobility::Reclaimable", sites[0])),
        "file_class does not mark {} reclaimable:\n{class}", sites[0]);
}
