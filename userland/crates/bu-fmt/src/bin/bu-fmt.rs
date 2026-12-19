//! Suite probe for numfmt, du and printf.
#![forbid(unsafe_code)]
use bu_fmt::{number, BlockSize, Scale};
fn main() {
    let mut args = std::env::args().skip(1);
    let arg = args.next().unwrap();
    if let Some(mode) = arg.strip_prefix("--to=") {
        let scale = match mode {
            "si" => Scale::Si,
            "iec" => Scale::Iec,
            "iec-i" => Scale::IecI,
            _ => unreachable!(),
        };
        for n in args {
            println!("{}", scale.format(n.parse().unwrap()));
        }
    } else if arg == "--apparent-size" {
        let spec = args.next().unwrap();
        let block = BlockSize::parse(spec.strip_prefix("--block-size=").unwrap()).unwrap();
        let name = args.next().unwrap();
        println!(
            "{}\t{name}",
            block.format(std::fs::metadata(&name).unwrap().len().into())
        );
    } else if arg == "blocks" {
        for bad in ["", "0", "1XB", "-2", "18446744073709551616Q"] {
            assert!(BlockSize::parse(bad).is_none());
        }
        assert_eq!(BlockSize::parse("'2K").unwrap().format(2049), "2");
        assert_eq!(Scale::Iec.format(u64::MAX.into()), "16E");
        assert_eq!(number("%.0d", "0").unwrap(), "");
        assert_eq!(number("%.3g", "0.00012345").unwrap(), "0.000123");
        println!("ok");
    } else {
        let fields: Vec<_> = arg
            .split_whitespace()
            .zip(args)
            .map(|(spec, v)| number(spec, &v).unwrap())
            .collect();
        println!("{}", fields.join(" "));
    }
}
