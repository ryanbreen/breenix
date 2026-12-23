#[path = "../../crates/bu-man/tests/host/mod.rs"]
mod host;
use host::Host;

const BIN: &str = env!("CARGO_BIN_EXE_apropos");

/// An image is built with a whatis file, which serves where mandb(8) has not
/// made an index.
const WHATIS: &str = "cp\t1\tcopy files\ncpio\t1\tcopy files to and from archives\n";

#[test]
fn conventions() {
    let host = Host::new("apropos");
    host.conventions(BIN, "apropos");
    let nothing = (1, String::new(), "apropos what?\n".to_owned());
    assert_eq!(host.run(BIN, &[]), nothing);
}

#[test]
fn image_index() {
    let host = Host::new("apropos-image");
    host.file("m/whatis", WHATIS);
    let cp = "cp (1)               - copy files\n";
    let cpio = "cpio (1)             - copy files to and from archives\n";
    let found = |args: &[&str]| host.run(BIN, &[&["-M", "m"], args].concat()).1;
    assert_eq!(found(&["copy"]), format!("{cp}{cpio}"));
    assert_eq!(found(&["-a", "copy", "from"]), cpio);
    // The last word of a summary counts too.
    assert_eq!(found(&["-w", "archives"]), cpio);
    assert_eq!(found(&["-w", "arch"]), "");
}
