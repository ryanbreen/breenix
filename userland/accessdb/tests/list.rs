#[path = "../../crates/bu-man/tests/host/mod.rs"]
mod host;
use host::Host;

const BIN: &str = env!("CARGO_BIN_EXE_accessdb");

#[test]
fn conventions() {
    let host = Host::new("accessdb");
    host.conventions(BIN, "accessdb");
    assert_eq!(host.run(BIN, &["a", "b"]).0, 1);
}

#[test]
fn other_files_are_refused() {
    let host = Host::new("accessdb-other");
    for text in [
        "",
        "text\n",
        "wonderland-man-index 2\n",
        "wonderland-man-index 1\nE\tshort\n",
    ] {
        host.file("index.db", text);
        let err = "accessdb: can't open index.db for reading: Invalid argument\n";
        assert_eq!(
            host.run(BIN, &["index.db"]),
            (2, String::new(), err.to_owned())
        );
    }
}
