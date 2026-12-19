use bu_probe::{erase, probe};
use std::io::Cursor;
#[test]
fn both_partition_table_headers_and_protective_record() {
    let mut b = vec![0; 65536];
    b[450] = 0xee;
    b[510..512].copy_from_slice(&[85, 170]);
    for offset in [512, 65024] {
        b[offset..offset + 8].copy_from_slice(b"EFI PART");
        b[offset + 56] = 1;
    }
    let mut f = Cursor::new(b);
    let found = probe(&mut f).unwrap();
    assert_eq!(
        found.iter().map(|s| s.kind).collect::<Vec<_>>(),
        ["gpt", "gpt", "PMBR"]
    );
    assert!(found[0].uuid.starts_with("00000001"));
    for sig in found {
        erase(&mut f, &sig).unwrap();
    }
    assert!(probe(&mut f).unwrap().is_empty());
    assert_eq!(f.get_ref()[450], 0xee);
}
#[test]
fn ext_label_is_bytes_and_false_boot_marker_is_not_fat() {
    let mut b = vec![0; 2048];
    b[1080..1082].copy_from_slice(&[83, 239]);
    b[1144] = 255;
    b[54..62].copy_from_slice(b"FAT16   ");
    let found = probe(&mut Cursor::new(b)).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].label, [255]);
}
