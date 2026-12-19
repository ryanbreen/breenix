use bu_mount::{descendants, parse};
#[test]
fn parent_ids_and_escaped_bytes() {
    let rows=parse(b"1 0 0:0 / / rw - root root rw\n2 1 8:1 / /a rw shared:3 - ext2 img rw\n3 2 0:1 / /a/b\\040\xff rw - ufs srv rw\n4 1 8:2 / /ab rw - ext2 img2 rw\n",true).unwrap();
    assert_eq!(rows[2].target.as_encoded_bytes(), b"/a/b \xff");
    assert_eq!(descendants(&rows, 1), vec![2, 1]);
    let table = parse(b"d\\134040 /mnt minix rw 0 2\n# skip\n", false).unwrap();
    assert_eq!(table[0].source, "d\\040");
    assert_eq!(table[0].pass, 2);
}
