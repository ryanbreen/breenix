//! psfxtable(1): add, read out, replace, or remove a console font's Unicode
//! table. psfaddtable, psfgettable, and psfstriptable are its common uses.
#![forbid(unsafe_code)]
use bu_psf::tool::{about, Job, NewTable, Request, Tool};
use std::{ffi::OsString, process::ExitCode};

const TOOL: Tool = Tool {
    name: "psfxtable",
    version: env!("CARGO_PKG_VERSION"),
    help: "Usage: psfxtable [-i infont] [-o outfont] [-it intable] [-ot outtable] [-nt]
Read a console font and write it, its Unicode table, or both.

  -i, -if INFONT   read this font (default: standard input)
  -o, -of OUTFONT  write the font here
  -it INTABLE      give the font written the table in this text file
  -ot OUTTABLE     write the table of INFONT here, as text
  -nt              write the font without a table
  -h, --help       show this help
  -V, --version    show the version

A file named - is standard input or standard output.",
};

/// The options are whole words, so they cannot be grouped or abbreviated.
/// The last use of an option wins, and -nt wins over -it.
fn request(args: Vec<OsString>) -> Request {
    if args.is_empty() {
        return Request::Usage;
    }
    if let Some(request) = about(&args) {
        return request;
    }
    let mut job = Job {
        font: "-".into(),
        table: NewTable::Keep,
        font_out: None,
        table_out: None,
    };
    let (mut table, mut strip) = (None, false);
    let mut words = args.into_iter();
    while let Some(word) = words.next() {
        let word = word.to_str().unwrap_or_default();
        if word == "-nt" {
            strip = true;
            continue;
        }
        let Some(value) = words.next() else {
            return Request::Usage;
        };
        match word {
            "-i" | "-if" => job.font = value,
            "-o" | "-of" => job.font_out = Some(value),
            "-it" => table = Some(value),
            "-ot" => job.table_out = Some(value),
            _ => return Request::Usage,
        }
    }
    if strip {
        job.table = NewTable::Strip;
    } else if let Some(table) = table {
        job.table = NewTable::Read(table);
    }
    Request::Run(job)
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    TOOL.answer(request(argv.skip(1).collect()))
}
