#![forbid(unsafe_code)]
fn main() {
    for (v, n) in [(false, 14), (true, 30)] {
        let mut f = std::io::Cursor::new(vec![0; 65536]);
        bu_minix::format(&mut f, 64, v, n, true, None).unwrap();
        let x = bu_minix::Layout::read(&mut f).unwrap();
        assert_eq!(x.v2, v);
        assert_eq!(
            bu_minix::check(&mut f, bu_minix::Repair::Never, &mut std::io::sink()).unwrap(),
            0
        );
        println!("{}", x.names);
    }
}
