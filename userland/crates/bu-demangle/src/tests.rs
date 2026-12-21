use super::demangle;

#[test]
fn template_substitutions_and_qualifiers() {
    assert_eq!(
        demangle(b"_ZNK3BoxIiE3getERKS0_", true),
        b"Box<int>::get(Box<int> const&) const"
    );
    assert_eq!(demangle(b"_Z3runIiEvT_", true), b"void run<int>(int)");
    assert_eq!(
        demangle(b"_Z2idRKiS0_", true),
        b"id(int const&, int const&)"
    );
}

#[test]
fn source_name_length_counts_bytes() {
    assert_eq!(demangle(b"_Z1\xff", true), b"\xff");
}

#[test]
fn invalid_names_are_preserved() {
    for name in [
        b"_Z1fS0_".as_slice(),
        b"_Z99999999999999999999999999999",
        b"_ZN3fooEv,",
    ] {
        assert_eq!(demangle(name, true), name);
    }
}
