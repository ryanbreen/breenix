//! isosize(8).
#![forbid(unsafe_code)]
use bu_opt::{Arg::*, Spec};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::{ffi::OsString, process::ExitCode};
const NAME: &str = "isosize";
fn fail(msg: impl AsRef<std::ffi::OsStr>) -> ! {
    bu_run::fail(NAME, msg, 1)
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    let p = bu_opt::parse_native(
        &[
            Spec::new("sectors", Some('x'), Flag),
            Spec::new("divisor", Some('d'), Required),
            Spec::new("help", Some('h'), Flag),
            Spec::new("version", Some('V'), Flag),
        ],
        &args,
        false,
        |_| false,
    )
    .unwrap_or_else(|mut e| {
        e.push(format!("\nTry '{NAME} --help' for more information."));
        fail(e)
    });
    for o in &p.options {
        match o.name {
            "help" => {
                println!("Usage: isosize [-x] [-d NUMBER] IMAGE...\nRead the primary volume descriptor and multiply its block count by its logical block size.\nTrailing padding does not contribute.\nUse -d to divide the byte count or -x to show both factors.\n-x,--sectors\n-d ARG,--divisor ARG\n-h,--help\n-V,--version");
                return ExitCode::SUCCESS;
            }
            "version" => {
                println!("{NAME} {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            _ => (),
        }
    }

    let mut divisor = 1;
    let mut sectors = false;
    for o in p.options {
        match o.name {
            "sectors" => sectors = true,
            "divisor" => {
                divisor = o
                    .value
                    .and_then(|v| v.to_str()?.parse::<u64>().ok())
                    .filter(|&n| n > 0)
                    .unwrap_or_else(|| fail("invalid divisor"))
            }
            _ => unreachable!(),
        }
    }
    if p.operands.is_empty() {
        fail("no device specified")
    }
    let many = p.operands.len() > 1;
    let mut errors = 0;
    let mut out = io::stdout().lock();
    for path in &p.operands {
        match size(path) {
            Ok((count, block)) => {
                if many
                    && out
                        .write_all(path.as_encoded_bytes())
                        .and_then(|_| out.write_all(b": "))
                        .is_err()
                {
                    return ExitCode::FAILURE;
                }
                let r = if sectors {
                    writeln!(out, "sector count: {count}, sector size: {block}")
                } else {
                    writeln!(out, "{}", u64::from(count) * u64::from(block) / divisor)
                };
                if r.is_err() {
                    return ExitCode::FAILURE;
                }
            }
            Err(e) => {
                errors += 1;
                let _ = io::stderr().lock().write_all(
                    &[
                        b"isosize: " as &[u8],
                        path.as_encoded_bytes(),
                        b": ",
                        bu_run::file_error(&e).as_bytes(),
                        b"\n",
                    ]
                    .concat(),
                );
            }
        }
    }
    ExitCode::from(if errors == 0 {
        0
    } else if errors == p.operands.len() {
        32
    } else {
        64
    })
}
// ECMA-119, volume descriptor set and primary volume descriptor.
fn size(path: &std::ffi::OsStr) -> io::Result<(u32, u16)> {
    let mut f = std::fs::File::open(path)?;
    f.seek(SeekFrom::Start(16 * 2048))?;
    let mut d = [0; 2048];
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "not an ISO 9660 image");
    loop {
        f.read_exact(&mut d)?;
        if &d[1..6] != b"CD001" || d[6] != 1 || d[0] == 255 {
            return Err(invalid());
        }
        if d[0] == 1 {
            break;
        }
    }
    let blocks = u32::from_le_bytes(d[80..84].try_into().unwrap());
    let bytes = u16::from_le_bytes([d[128], d[129]]);
    if bytes == 0
        || blocks == 0
        || blocks.to_be_bytes() != d[84..88]
        || bytes.to_be_bytes() != d[130..132]
    {
        return Err(invalid());
    }
    Ok((blocks, bytes))
}
