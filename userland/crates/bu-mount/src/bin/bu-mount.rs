#![forbid(unsafe_code)]
fn main() {
    let m = bu_mount::parse(
        b"4 2 8:1 / /test\\040point rw shared:1 - minix disk rw\n",
        true,
    )
    .unwrap();
    assert_eq!(m[0].parent, Some(2));
    std::io::Write::write_all(&mut std::io::stdout(), m[0].target.as_encoded_bytes()).unwrap();
    println!();
}
