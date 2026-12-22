use super::*;
use bu_swap::{Header, HEADER};
use std::{fs, path::PathBuf};

fn call(args: &[&OsStr]) -> (u8, String, String) {
    let args: Vec<OsString> = args.iter().map(|&a| a.to_owned()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = run(&args, &mut out, &mut err);
    (status, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

fn area(label: &[u8], page: u64) -> Vec<u8> {
    let header = Header { last_page: 15, uuid: [0x11; 16], label: bu_swap::label(label).0, big_endian: false };
    let mut bytes = vec![0; HEADER as usize];
    bytes.extend(header.page(page));
    bytes.repeat(4)
}

fn scratch(name: &str, bytes: &[u8]) -> PathBuf {
    let path = std::env::temp_dir().join(format!("swaplabel-{name}-{}", std::process::id()));
    fs::write(&path, bytes).unwrap();
    path
}

#[test]
fn a_sixteen_kib_area_is_found_by_its_signature() {
    // An area made on a host with 16 KiB pages has its signature further in.
    let path = scratch("large", &area(b"big", 16384));
    let (status, out, _) = call(&[path.as_os_str()]);
    assert_eq!((status, out.as_str()), (0, "LABEL: big\nUUID:  11111111-1111-1111-1111-111111111111\n"));
    assert_eq!(call(&[OsStr::new("-L"), OsStr::new("new"), path.as_os_str()]).0, 0);
    assert_eq!(&fs::read(&path).unwrap()[1052..1056], b"new\0");
    fs::remove_file(path).unwrap();
}

#[test]
fn a_short_file_is_not_an_area() {
    let path = scratch("short", b"SWAPSPACE2");
    let (status, _, err) = call(&[path.as_os_str()]);
    assert_eq!(status, 1);
    assert!(err.ends_with(": not a valid swap partition\n"));
    fs::remove_file(path).unwrap();
}

#[test]
fn help_and_version() {
    let (status, out, _) = call(&[OsStr::new("--help")]);
    assert_eq!(status, 0);
    assert!(out.starts_with("Usage: swaplabel [options] device\n"));
    let (status, out, _) = call(&[OsStr::new("-V")]);
    assert_eq!(status, 0);
    assert!(out.starts_with("swaplabel (Wonderland) "));
}
