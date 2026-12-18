#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::{
    fs::File,
    io::{self, BufReader, Read, Write},
    process::ExitCode,
};
const Z85: &[u8] =
    b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ.-:+=^!/*?&<>()[]{}@%$#";

const OPTIONS: &[Spec] = &[
    Spec::new("decode", Some('d'), Arg::Flag),
    Spec::new("ignore-garbage", Some('i'), Arg::Flag),
    Spec::new("wrap", Some('w'), Arg::Required),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
    Spec::new("base64", None, Arg::Flag),
    Spec::new("base64url", None, Arg::Flag),
    Spec::new("base32", None, Arg::Flag),
    Spec::new("base32hex", None, Arg::Flag),
    Spec::new("base16", None, Arg::Flag),
    Spec::new("base2msbf", None, Arg::Flag),
    Spec::new("base2lsbf", None, Arg::Flag),
    Spec::new("z85", None, Arg::Flag),
    Spec::new("base58", None, Arg::Flag),
];

fn invalid() -> io::Error {
    io::Error::other("invalid input")
}

struct Codec<'a> {
    name: &'a str,
    decode: bool,
    ignore: bool,
    wrap: usize,
}

impl Codec<'_> {
    fn convert(&self, input: impl Read, out: &mut impl Write) -> io::Result<()> {
        let alphabet: &[u8] = match self.name {
            "base64" => b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/",
            "base64url" => b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_",
            "base32" => b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567",
            "base32hex" => b"0123456789ABCDEFGHIJKLMNOPQRSTUV",
            "base16" => b"0123456789ABCDEF",
            "base58" => b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz",
            "z85" => Z85,
            _ => b"01",
        };
        let mut lookup = [255; 256];
        for (i, b) in alphabet.iter().enumerate() {
            lookup[*b as usize] = i as u8;
            if self.name == "base16" {
                lookup[b.to_ascii_lowercase() as usize] = i as u8;
            }
        }
        let mut column = 0;
        let mut emit = |b: u8| -> io::Result<()> {
            out.write_all(&[b])?;
            if !self.decode && self.wrap != 0 {
                column += 1;
                if column == self.wrap {
                    out.write_all(b"\n")?;
                    column = 0;
                }
            }
            Ok(())
        };
        let bytes = BufReader::new(input).bytes();
        let mut acc = 0u64;
        let mut bits = 0;
        let mut count = 0usize;
        let mut padding = 0;
        let step = alphabet.len().ilog2();
        let group = match step {
            6 => 4,
            5 => 8,
            _ => 1,
        };
        let lsb = self.name == "base2lsbf";
        // Base58 has no independently decodable groups. Store little-endian digits.
        let mut digits = Vec::<u8>::new();
        for byte in bytes {
            let mut b = byte?;
            if self.decode {
                if b == b'\n' {
                    continue;
                }
                if b == b'=' && matches!(alphabet.len(), 32 | 64) {
                    if padding == 0 && (bits >= step || bits == 0 || acc != 0) {
                        return Err(invalid());
                    }
                    padding += 1;
                    if (count + padding) % group == 0 {
                        padding = 0;
                        bits = 0;
                        acc = 0;
                        count = 0
                    }
                    continue;
                }
                b = lookup[b as usize];
                if b == 255 {
                    if self.ignore {
                        continue;
                    }
                    return Err(invalid());
                }
                if padding != 0 {
                    return Err(invalid());
                }
            } else if lsb {
                b = b.reverse_bits()
            }
            count += 1;
            match self.name {
                "base58" => {
                    let (from, to) = if self.decode { (58, 256) } else { (256, 58) };
                    if b == 0 && digits.is_empty() {
                        emit(if self.decode { 0 } else { alphabet[0] })?;
                        continue;
                    }
                    let mut carry = u32::from(b);
                    for d in &mut digits {
                        carry += u32::from(*d) * from;
                        *d = (carry % to) as u8;
                        carry /= to;
                    }
                    while carry != 0 {
                        digits.push((carry % to) as u8);
                        carry /= to;
                    }
                }
                "z85" => {
                    acc = acc * if self.decode { 85 } else { 256 } + u64::from(b);
                    if count == if self.decode { 5 } else { 4 } {
                        if self.decode {
                            for c in u32::try_from(acc).map_err(|_| invalid())?.to_be_bytes() {
                                emit(c)?
                            }
                        } else {
                            for i in (0..5).rev() {
                                emit(Z85[(acc / 85u64.pow(i) % 85) as usize])?
                            }
                        }
                        acc = 0;
                        count = 0;
                    }
                }
                _ => {
                    let (take, give) = if self.decode { (step, 8) } else { (8, step) };
                    acc = (acc << take) | u64::from(b);
                    bits += take;
                    while bits >= give {
                        bits -= give;
                        let x = (acc >> bits) as u8;
                        emit(if self.decode {
                            if lsb {
                                x.reverse_bits()
                            } else {
                                x
                            }
                        } else {
                            alphabet[x as usize]
                        })?;
                        acc &= (1 << bits) - 1;
                    }
                }
            }
        }
        match self.name {
            "base58" => {
                for &d in digits.iter().rev() {
                    emit(if self.decode { d } else { alphabet[d as usize] })?
                }
            }
            "z85" if count != 0 => {
                return Err(if self.decode {
                    invalid()
                } else {
                    io::Error::other("invalid input (length must be multiple of 4 characters)")
                })
            }
            _ if self.decode => {
                if padding != 0 || bits >= step || (step < 5 && bits != 0) {
                    return Err(invalid());
                }
            }
            _ if bits > 0 => {
                emit(alphabet[(acc << (step - bits)) as usize])?;
                let symbols = (count % (group * step as usize / 8) * 8).div_ceil(step as usize);
                for _ in symbols..group {
                    emit(b'=')?
                }
            }
            _ => (),
        }
        if column != 0 {
            out.write_all(b"\n")?
        }
        Ok(())
    }
}

const BASE64: Codec<'static> = Codec {
    name: "base64",
    decode: false,
    ignore: false,
    wrap: 0,
};

/// Write a padded base64 field without line breaks.
pub fn write_base64(bytes: &[u8], out: &mut impl Write) -> io::Result<()> {
    BASE64.convert(bytes, out)
}

/// Decode one canonical field. The streaming decoder also accepts line
/// breaks and concatenated groups, so compare with the unwrapped encoding.
pub fn decode_base64(field: &[u8]) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    Codec {
        decode: true,
        ..BASE64
    }
    .convert(field, &mut bytes)
    .ok()?;
    let mut canonical = Vec::new();
    write_base64(&bytes, &mut canonical).ok()?;
    (canonical == field).then_some(bytes)
}

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    run_with_args("basenc", env!("CARGO_PKG_VERSION"), argv)
}

pub fn run_with_args(
    name: &str,
    version: &str,
    argv: impl Iterator<Item = std::ffi::OsString>,
) -> ExitCode {
    let diag = Diagnostics(name);
    let args = argv.skip(1).collect::<Vec<_>>();
    let parsed = match bu_opt::getopt_long(
        if name == "basenc" {
            OPTIONS
        } else {
            &OPTIONS[..5]
        },
        &args,
    ) {
        Ok(p) => p,
        Err(e) => return diag.usage(e, 1),
    };
    let mut c = Codec {
        name,
        decode: false,
        ignore: false,
        wrap: 76,
    };
    let choices = if name == "basenc" {
        "Select --base64, --base64url, --base32, --base32hex, --base16,\n--base2msbf, --base2lsbf, --base58 or --z85.\n"
    } else {
        ""
    };
    let help = format!(
        "Usage: {name} [OPTION]... [FILE]
{choices}Encode standard input or FILE. Use -d to decode, -i to discard noise and
-w N to wrap at N columns (0 disables wrapping).
"
    );
    for o in parsed.options {
        match o.name {
            "help" => return diag.help(&help, 0),
            "version" => return diag.version(version, 0),
            "decode" => c.decode = true,
            "ignore-garbage" => c.ignore = true,
            "wrap" => {
                let w = o.value.unwrap().to_str().unwrap_or_default();
                let Ok(n) = w.parse() else {
                    return diag.error(
                        format!(
                            "invalid wrap size: ‘{}’",
                            bu_diag::option_value(o.value.unwrap())
                        ),
                        1,
                    );
                };
                c.wrap = n
            }
            s => c.name = s,
        }
    }
    if c.name == "basenc" {
        return diag.usage("missing encoding type", 1);
    }
    if parsed.operands.len() > 1 {
        return diag.usage(
            format!(
                "extra operand ‘{}’",
                bu_quote::diagnostic(parsed.operands[1])
            ),
            1,
        );
    }
    diag.finish(
        bu_sys::default_sigpipe().and_then(|()| {
            bu_io::stdout(|out| {
                let result = match parsed.operands.first() {
                    Some(f) if *f != "-" => c.convert(
                        File::open(f).map_err(|e| {
                            io::Error::other(format!(
                                "{}: {}",
                                bu_quote::diagnostic(f),
                                bu_diag::file_error(&e)
                            ))
                        })?,
                        out,
                    ),
                    _ => c.convert(io::stdin().lock(), out),
                };
                out.flush()?;
                result
            })
        }),
        0,
    )
}
