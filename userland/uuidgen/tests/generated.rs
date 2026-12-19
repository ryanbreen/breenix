//! The suite comparator can mask a single alphanumeric field. Check the
//! entire UUID layout here, with the variable bits supplied by the OS.
use bu_uuid::{Uuid, Variant};
#[test]
fn generated_layouts() {
    for (arg, reference) in [
        ("-r", include_bytes!("captures/random.out")),
        ("-t", include_bytes!("captures/time.out")),
    ] {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_uuidgen"))
            .arg(arg)
            .output()
            .unwrap();
        assert!(out.status.success());
        assert!(out.stderr.is_empty());
        let parse = |b: &[u8]| Uuid::parse(b.strip_suffix(b"\n").unwrap()).unwrap();
        let id = parse(&out.stdout);
        assert_eq!(id.variant(), Variant::Rfc);
        assert_eq!(id.version(), parse(reference).version());
        assert_eq!(format!("{id}\n").as_bytes(), out.stdout);
    }
}
