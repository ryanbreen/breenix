//! psfaddtable(1): give a console font the Unicode table in a text file.
#![forbid(unsafe_code)]
use bu_psf::tool::{about, Job, NewTable, Request, Tool};
use std::{ffi::OsString, process::ExitCode};

const TOOL: Tool = Tool {
    name: "psfaddtable",
    version: env!("CARGO_PKG_VERSION"),
    help: "Usage: psfaddtable infont intable outfont
Write INFONT to OUTFONT with the Unicode table in the text file INTABLE,
in place of any table INFONT has.

INFONT and INTABLE may be -, standard input, and OUTFONT -, standard output.

  -h, --help     show this help
  -V, --version  show the version",
};

fn request(args: Vec<OsString>) -> Request {
    if let Some(request) = about(&args) {
        return request;
    }
    let Ok([font, table, out]) = <[OsString; 3]>::try_from(args) else {
        return Request::Usage;
    };
    Request::Run(Job {
        font,
        table: NewTable::Read(table),
        font_out: Some(out),
        table_out: None,
    })
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    TOOL.answer(request(argv.skip(1).collect()))
}
