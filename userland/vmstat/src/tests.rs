use super::*;
#[test]
fn rates_and_missing_active() {
    let read = |dir: &str| {
        Sample::read(&Proc::new(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(dir),
        ))
        .unwrap()
    };
    let a = read("before");
    let b = read("after");
    assert_eq!(
        b.values(Some(&a), 2., true, b'K').join(" "),
        "2 1 64 512 - - 4 8 6 10 11 17 20 30 40 10 0 0"
    );
    assert_eq!(
        a.values(None, 10., false, b'K').join(" "),
        "1 0 64 512 32 72 0 0 2 3 10 20 10 20 70 0 0 0"
    );
}
