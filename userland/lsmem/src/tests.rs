//! The suite drives lsmem over fixture trees; these cover the size format at
//! its rounding edges, the default tree, and the help and version output.
use super::*;

#[test]
fn sizes_round_thousandths_to_tenths() {
    // Observed in the reference: 1.625M shows 1.6M, 3.25M 3.3M, and 2000
    // bytes 2K; 1000 bytes stay in bytes.
    for (bytes, text) in [
        (1, "1B"),
        (1000, "1000B"),
        (1024, "1K"),
        (1536, "1.5K"),
        (2000, "2K"),
        (0x1a_0000, "1.6M"),
        (0x34_0000, "3.3M"),
        (0x38_0000, "3.5M"),
        (0x1c_0000, "1.8M"),
        (0x199_9999, "25.6M"),
        (0x4800_0000, "1.1G"),
        (0x1_0000_0000_0000, "256T"),
        (u64::MAX, "16E"),
    ] {
        assert_eq!(human(bytes), text, "{bytes}");
    }
}

#[test]
fn block_sizes_read_as_strtoull_does() {
    assert_eq!(hex(b"8000000\n"), 0x800_0000);
    assert_eq!(hex(b"0x10"), 0x10);
    assert_eq!(hex(b"zz"), 0);
}

#[test]
fn zone_words_take_their_usual_spelling() {
    // Observed in the reference: case does not matter, and a word that is no
    // zone shows as Unknown.
    for (word, name) in [
        ("none", "None"),
        ("NONE", "None"),
        ("dma", "DMA"),
        ("dma32", "DMA32"),
        ("normal", "Normal"),
        ("HIGHMEM", "Highmem"),
        ("movable", "Movable"),
        ("device", "Device"),
        ("foo", "Unknown"),
        ("Dma32x", "Unknown"),
    ] {
        assert_eq!(zone_name(word.as_bytes()), name.as_bytes(), "{word}");
    }
}

#[test]
fn an_unknown_column_names_the_rest_of_the_list() {
    assert_eq!(column_list(OsStr::new("STATE,BOGUS,NODE")), Err(Some("unknown column: BOGUS,NODE".into())));
    assert_eq!(column_list(OsStr::new("state,node")), Ok(vec![Column::State, Column::Node]));
}

fn call(args: &[&str]) -> (u8, String, String) {
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = run(&args, &mut out, &mut err);
    (status, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

#[test]
fn the_default_root_is_the_system() {
    // With no --sysroot, lsmem reads /sys; a host without one reports it.
    if !Path::new(MEMORY).exists() {
        assert_eq!(call(&[]), (1, String::new(), format!("lsmem: cannot open {MEMORY}: No such file or directory\n")));
    }
}

#[test]
fn help_and_version() {
    let (status, out, _) = call(&["--help"]);
    assert_eq!(status, 0);
    assert!(out.starts_with("\nUsage:\n lsmem [options]\n"));
    assert!(out.contains("      ZONES  valid zones for the memory range\n"));
    let (status, out, _) = call(&["-V"]);
    assert_eq!(status, 0);
    assert!(out.starts_with("lsmem (Wonderland) "));
}
