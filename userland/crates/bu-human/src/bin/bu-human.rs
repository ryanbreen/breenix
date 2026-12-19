//! Compare apparent sizes alone so filesystem allocation cannot affect results.
#![forbid(unsafe_code)]
use bu_human::{parse, BlockSize, Display, Scale};

fn rules() {
    for bad in [
        "",
        "'",
        "0",
        "1XB",
        "-2",
        "08",
        "1Ki",
        "''K",
        "340282366920938463463374607431768211456",
    ] {
        assert!(parse(bad).is_none(), "{bad}");
    }
    assert_eq!(parse("'k").unwrap().format(1025), "2K");
    assert_eq!(parse("1MiB").unwrap().format(1_000_001), "1");
    assert_eq!(parse("MB").unwrap().format(1_000_001), "2MB");
    assert_eq!(parse("QiB").unwrap().format(1 << 100), "1QiB");
    assert_eq!(
        parse("human-readable").unwrap().format(1023 * 1024 + 1),
        "1.0M"
    );
    assert_eq!(parse("si").unwrap().format(999001), "1.0M");
    let env = |key| match key {
        "DF_BLOCK_SIZE" => Some("4K"),
        "BLOCK_SIZE" => Some("2K"),
        _ => None,
    };
    assert_eq!(Display::Df.resolve(env).format(4096), "1");
    assert_eq!(Display::FileSize.resolve(env).format(4096), "2");
    let legacy = |key| match key {
        "BLOCKSIZE" => Some("2K"),
        "POSIXLY_CORRECT" => Some(""),
        _ => None,
    };
    assert_eq!(Display::FileSize.resolve(legacy).format(4096), "4096");
    assert_eq!(Display::LsBlocks.resolve(legacy).format(4096), "2");
    for display in [Display::LsBlocks, Display::FileSize] {
        let invalid = |key| match key {
            "LS_BLOCK_SIZE" => Some("wrong"),
            "BLOCK_SIZE" => Some("4K"),
            _ => None,
        };
        assert_eq!(display.resolve(invalid).format(1_000_000), "977");
        let posix = |key| match key {
            "BLOCK_SIZE" => Some("0"),
            "POSIXLY_CORRECT" => Some(""),
            _ => None,
        };
        assert_eq!(display.resolve(posix).format(1_000_000), "1954");
    }
    println!("ok");
}

fn main() {
    let mut args = std::env::args().skip(1).peekable();
    if args.next().unwrap() == "rules" {
        return rules();
    }
    let env: std::collections::HashMap<_, _> = std::env::vars().collect();
    let size = match args.peek().unwrap().as_str() {
        "-h" => BlockSize::Human(Scale::Iec),
        "--si" => BlockSize::Human(Scale::Si),
        arg if arg.starts_with("--block-size=") => parse(arg.split_once('=').unwrap().1).unwrap(),
        _ => Display::Du.resolve(|key| env.get(key).map(String::as_str)),
    };
    for path in args.filter(|arg| !arg.starts_with('-')) {
        let bytes = std::fs::metadata(&path).unwrap().len();
        println!("{}\t{path}", size.format(bytes.into()));
    }
}
