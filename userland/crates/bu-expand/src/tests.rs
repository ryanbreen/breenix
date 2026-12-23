use super::*;

#[test]
fn suffixes_name_the_format_and_the_plain_file() {
    for (family, name, found) in [
        (Family::Xz, "a.tar.gz", Some((Gzip, "a.tar"))),
        (Family::Xz, "d.x/a-z", Some((Gzip, "d.x/a"))),
        (Family::Xz, "a.taz", Some((Gzip, "a.tar"))),
        (Family::Xz, "a.tlz", Some((Xz, "a.tar"))),
        (Family::Xz, "a.lz4", Some((Lz4, "a"))),
        (Family::Xz, "a.tzst", Some((Zstd, "a.tar"))),
        (Family::Xz, "d/.xz", None),
        (Family::Xz, "xz", None),
        (Family::Bzip2, "a.tbz", Some((Bzip2, "a.tar"))),
        (Family::Bzip2, "a.xz", None),
        (Family::Bzip2, ".bz2", None),
    ] {
        let found = found.map(|(format, base)| (format, base.into()));
        assert_eq!(family.suffix(OsStr::new(name)), found, "{name}");
    }
}

#[test]
fn contents_name_the_format() {
    let end = b"BZh9\x17\x72\x45\x38\x50\x90\0\0\0\0";
    for (family, data, found) in [
        (Family::Bzip2, &b"BZh91AY&SY rest"[..], true),
        (Family::Bzip2, end, true),
        (Family::Bzip2, b"BZh9 is text\n", false),
        (Family::Bzip2, b"BZh", false),
        (Family::Xz, b"\xfd7zXZ\0\0\x04", true),
        (
            Family::Xz,
            b"\x5d\0\0\x80\0\xff\xff\xff\xff\xff\xff\xff\xff",
            true,
        ),
        (Family::Xz, b"] a line of text\n", false),
        (Family::Xz, b"", false),
    ] {
        assert_eq!(family.holds(&mut &data[..]).unwrap(), found, "{data:?}");
    }
}
