use bu_minix::{check, format, Repair};
use std::io::Cursor;
#[test]
fn last_zone_after_reserved_bitmap_bit() {
    let mut f = Cursor::new(vec![0; 8197 * 1024]);
    let x = format(&mut f, 8197, false, 30, false, Some(32)).unwrap();
    assert_eq!(x.first, 6);
    assert_eq!(check(&mut f, Repair::Never, &mut Vec::new()).unwrap(), 0);
}
#[test]
fn formats_and_repairs_both_inode_sizes() {
    for (v2, n, links) in [(false, 14, 13), (true, 30, 2)] {
        let mut f = Cursor::new(vec![0; 65536]);
        let layout = format(&mut f, 64, v2, n, true, None).unwrap();
        assert_eq!(layout.first, if v2 { 6 } else { 5 });
        assert_eq!(check(&mut f, Repair::Never, &mut Vec::new()).unwrap(), 0);
        let before = f.get_ref().clone();
        f.get_mut()[4096 + links] = 1;
        assert_eq!(check(&mut f, Repair::Never, &mut Vec::new()).unwrap(), 4);
        assert_eq!(f.get_ref()[4096 + links], 1);
        assert_eq!(check(&mut f, Repair::Auto, &mut Vec::new()).unwrap(), 3);
        assert_eq!(*f.get_ref(), before);
    }
}
#[test]
fn refuses_directory_zone_in_metadata() {
    let mut f = Cursor::new(vec![0; 65536]);
    format(&mut f, 64, false, 30, false, None).unwrap();
    f.get_mut()[4096 + 14] = 2;
    let before = f.get_ref().clone();
    assert!(check(&mut f, Repair::Auto, &mut Vec::new()).is_err());
    assert_eq!(*f.get_ref(), before);
}

#[test]
fn sparse_directory_and_slash_in_stored_name() {
    let mut f = Cursor::new(vec![0; 65536]);
    let layout = format(&mut f, 64, false, 30, false, None).unwrap();
    let b = f.get_mut();
    b[4100..4104].copy_from_slice(&2048u32.to_le_bytes());
    let entry = layout.first * 1024 + 64;
    b[entry..entry + 5].copy_from_slice(b"\x01\0a/b");
    b[4109] = 3;
    assert_eq!(check(&mut f, Repair::Never, &mut Vec::new()).unwrap(), 0);
}
