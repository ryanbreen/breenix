//! mount(2)'s flag word, tmpfs(5)'s option string, and a line of
//! proc_pid_mountinfo(5), checked over the production parsers.
use crate::{
    attrs::MountFlags,
    errno::Errno,
    syscall_errno::EINVAL,
    vfs::{
        mount_request::{parse, tmpfs_options, Operation, TmpfsOptions},
        mountinfo::{device_numbers, push_line, Line},
    },
};

const NONE: MountFlags = MountFlags { read_only: false, nosuid: false, nodev: false, noexec: false };

#[test]
fn flags_select_one_operation_in_the_order_mount_2_gives() {
    let all = MountFlags { read_only: true, nosuid: true, nodev: true, noexec: true };
    for (word, operation, flags) in [
        (0, Operation::New, NONE),
        (15, Operation::New, all),
        // MS_REMOUNT, then with MS_BIND for the per-mount flags alone.
        (32 | 1, Operation::Remount { mount_only: false }, MountFlags { read_only: true, ..NONE }),
        (32 | 4096 | 2, Operation::Remount { mount_only: true }, MountFlags { nosuid: true, ..NONE }),
        // A bind and a move ignore the other bits.
        (4096 | 1, Operation::Bind, MountFlags { read_only: true, ..NONE }),
        (4096 | 8192 | 1024, Operation::Bind, NONE),
        (8192 | 1024 | 16384, Operation::Move, NONE),
        // A mount here is private already, so MS_PRIVATE and MS_SLAVE, with
        // and without MS_REC, have nothing to change.
        (1 << 18, Operation::Private, NONE),
        (1 << 18 | 16384, Operation::Private, NONE),
        (1 << 19 | 16384, Operation::Private, NONE),
        // MS_MGC_VAL in the top 16 bits is ignored; so is MS_SILENT.
        (0xc0ed_0000 | 4, Operation::New, MountFlags { nodev: true, ..NONE }),
        (0x8000 | (1 << 21), Operation::New, NONE),
    ] {
        let request = parse(word).unwrap_or_else(|error| panic!("{word:#x}: {error:?}"));
        assert_eq!((request.operation, request.flags), (operation, flags), "{word:#x}");
    }
}

#[test]
fn a_flag_this_kernel_does_not_enforce_is_refused() {
    // MS_SYNCHRONOUS, MS_NOATIME, MS_REC alone and on a bind, MS_UNBINDABLE,
    // MS_SHARED, two propagation types at once, and a bit mount(2) does not
    // name.
    for word in [16, 1024, 16384, 4096 | 16384, 1 << 17, 1 << 20, 3 << 18, 32 | 1024, 1 << 40] {
        assert_eq!(parse(word).err(), Some(Errno(EINVAL)), "{word:#x}");
    }
}

#[test]
fn tmpfs_options_read_every_form_tmpfs_5_documents() {
    let ram = 1000;
    let default = TmpfsOptions { pages: None, inodes: None, mode: None, uid: None, gid: None };
    for (text, expected) in [
        ("", default),
        ("size=1", TmpfsOptions { pages: Some(1), ..default }),
        ("size=4097", TmpfsOptions { pages: Some(2), ..default }),
        ("size=64k,mode=755", TmpfsOptions { pages: Some(16), mode: Some(0o755), ..default }),
        ("size=10M", TmpfsOptions { pages: Some(2560), ..default }),
        ("size=1g", TmpfsOptions { pages: Some(262_144), ..default }),
        ("size=25%", TmpfsOptions { pages: Some(250), ..default }),
        ("size=0", TmpfsOptions { pages: Some(0), ..default }),
        ("nr_blocks=2k,nr_inodes=3", TmpfsOptions { pages: Some(2048), inodes: Some(3), ..default }),
        ("mode=01777,uid=7,gid=8", TmpfsOptions { mode: Some(0o1777), uid: Some(7), gid: Some(8), ..default }),
        // No page of this kernel's tmpfs is ever swapped.
        ("noswap,,size=4096", TmpfsOptions { pages: Some(1), ..default }),
    ] {
        assert_eq!(tmpfs_options(text.as_bytes(), ram), Ok(expected), "{text}");
    }
    for text in [
        "size", "size=", "size=k", "size=-1", "size=1x", "size=5%k", "size=18446744073709551615g",
        "nr_blocks=5%", "nr_inodes=5%", "mode=8", "mode=10000", "mode=", "uid=x", "gid=4294967296",
        "huge=always", "bogus",
    ] {
        assert_eq!(tmpfs_options(text.as_bytes(), ram), Err(Errno(EINVAL)), "{text}");
    }
}

#[test]
fn a_mountinfo_line_has_the_documented_fields_and_escapes() {
    let mut out = Vec::new();
    push_line(&mut out, &Line {
        id: 36,
        parent: 35,
        device: (98, 0),
        root: b"/mnt1",
        point: b"/a b\\c\td\ne",
        options: "rw,nosuid",
        kind: "tmpfs",
        source: b"",
        super_options: "rw,size=64k",
    })
    .unwrap();
    push_line(&mut out, &Line {
        id: 1,
        parent: 1,
        device: (0, 5),
        root: b"/",
        point: b"/",
        options: "ro",
        kind: "breenfs",
        source: b"my disk",
        super_options: "ro",
    })
    .unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "36 35 98:0 /mnt1 /a\\040b\\134c\\011d\\012e rw,nosuid - tmpfs tmpfs rw,size=64k\n\
         1 1 0:5 / / ro - breenfs my\\040disk ro\n"
    );
}

#[test]
fn device_numbers_follow_makedev_3() {
    // The decoding bu-mount applies to st_dev, so a tool can match field 3
    // of a line with stat(2) of a file on that mount.
    for (dev, expected) in [(5, (0, 5)), (0x0801, (8, 1)), (0xffff_0002, (0xf00, 0xfff02))] {
        assert_eq!(device_numbers(dev), expected, "{dev:#x}");
    }
}
