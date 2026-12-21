use super::demangle;

#[test]
fn local_entities_and_member_functions() {
    for (input, expected) in [
        ("_ZZ4mainE1x", "main::x"),
        ("_ZGVZ4mainE1x", "guard variable for main::x"),
        ("_ZZ4mainENKUlvE_clEv", "main::{lambda()#1}::operator()() const"),
        ("_ZN12_GLOBAL__N_13fooEv", "(anonymous namespace)::foo()"),
        ("_ZThn8_N1D1fEv", "non-virtual thunk to D::f()"),
        ("_Z1fM1AKFvvE", "f(void (A::*)() const)"),
        ("_ZStlsISt11char_traitsIcEERSt13basic_ostreamIcT_ES5_PKc",
         "std::basic_ostream<char, std::char_traits<char> >& std::operator<< <std::char_traits<char> >(std::basic_ostream<char, std::char_traits<char> >&, char const*)"),
    ] {
        assert_eq!(demangle(input.as_bytes(), true), expected.as_bytes(), "{input}");
    }
}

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
