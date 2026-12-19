#![forbid(unsafe_code)]
fn main() {
    let mut b = vec![0; 81920];
    b[65536..65544].copy_from_slice(b"BREENFSS");
    b[65736..65742].copy_from_slice(b"sample");
    let s = bu_probe::probe(&mut std::io::Cursor::new(b)).unwrap();
    println!(
        "{} {}",
        s[0].kind,
        std::str::from_utf8(&s[0].label).unwrap()
    );
}
