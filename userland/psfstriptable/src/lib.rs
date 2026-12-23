//! psfstriptable(1): remove a console font's Unicode table.
#![forbid(unsafe_code)]
use bu_psf::tool::{about, Job, NewTable, Request, Tool};
use std::{ffi::OsString, process::ExitCode};

const TOOL: Tool = Tool {
    name: "psfstriptable",
    version: env!("CARGO_PKG_VERSION"),
    help: "Usage: psfstriptable infont outfont
Write the console font INFONT to OUTFONT without its Unicode table.

INFONT may be -, standard input, and OUTFONT -, standard output.

  -h, --help     show this help
  -V, --version  show the version",
};

fn request(args: Vec<OsString>) -> Request {
    if let Some(request) = about(&args) {
        return request;
    }
    let Ok([font, out]) = <[OsString; 2]>::try_from(args) else {
        return Request::Usage;
    };
    Request::Run(Job {
        font,
        table: NewTable::Strip,
        font_out: Some(out),
        table_out: None,
    })
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    TOOL.answer(request(argv.skip(1).collect()))
}
