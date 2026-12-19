use super::*;
#[test]
fn typed_filter() {
    let q = filter::parse(b"!(PID < 20 or FD != 1) and NAME =~ '^a\xff'").unwrap();
    for (pid, ok) in [("9", false), ("20", true)] {
        let get = |name: &str| match name {
            "PID" => pid.as_bytes().to_vec(),
            "FD" => b"1".to_vec(),
            "NAME" => b"a\xffz".to_vec(),
            _ => panic!(),
        };
        assert_eq!(q.test(&get).unwrap(), ok);
    }
    assert!(filter::parse(b"PID == 1 or UNKNOWN").is_err());
}
