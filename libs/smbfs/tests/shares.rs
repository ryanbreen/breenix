use smbfs::shares::parse_shares;

#[test]
fn bad_lines_are_reported_and_good_lines_load() {
    let table = "# shares\n\n//server/one /mnt/one smb credfile=/etc/one\n\
                 //server/missing /mnt/missing smb\n\
                 //server/type /mnt/type nfs credfile=/etc/type\n\
                 //server/relative mnt/relative smb credfile=/etc/relative\n\
                 //server/options /mnt/options smb port=0\n\
                 # another comment\n\
                 //server/two /mnt/two smb credfile=/etc/two,port=1445\n";
    let (entries, errors) = parse_shares(table);
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].source, "//server/one");
    assert_eq!(entries[0].directory, "/mnt/one");
    assert_eq!(entries[0].options, "credfile=/etc/one");
    assert_eq!(entries[1].source, "//server/two");
    assert_eq!(entries[1].directory, "/mnt/two");
    assert_eq!(entries[1].options, "credfile=/etc/two,port=1445");
    assert_eq!(errors.iter().map(|error| error.line).collect::<Vec<_>>(), [4, 5, 6, 7]);
    assert!(errors.iter().all(|error| !error.message.is_empty()));
}

#[test]
fn proc_mounts_lines_render_smb_mounts() {
    let mounts = "disk / ext2 rw 0 0\n\
                  //server/my\\040share /mnt/my\\040share ufs rw 0 0\n\
                  local /mnt/local ufs rw 0 0\n";
    assert_eq!(
        smbfs::shares::render_proc_mounts(mounts),
        "disk on / type ext2 (rw)\n//server/my share on /mnt/my share type smb (rw)\nlocal on /mnt/local type ufs (rw)\n"
    );
}

/// "Already mounted" is about the directory, however its line in the table
/// writes it.
#[test]
fn mount_all_skips_mounted_dirs() {
    let (shares, errors) = parse_shares("//server/one /mnt/one smb credfile=/etc/one\n//server/two /mnt/two smb credfile=/etc/two\n//server/three /mnt/three smb credfile=/etc/three\n//server/one /link/one/ smb credfile=/etc/one\n");
    assert!(errors.is_empty());
    let planned = smbfs::shares::plan_mount_all(&shares, "disk / ext2 rw 0 0\nother /mnt/one ext2 rw 0 0\n//server/two /mnt/two ufs rw 0 0\n",
        |path| path.trim_end_matches('/').replace("/link", "/mnt"));
    assert_eq!(planned.iter().map(|(directory, share)| (directory.as_str(), share.source.as_str())).collect::<Vec<_>>(),
        [("/mnt/three", "//server/three")]);
}
