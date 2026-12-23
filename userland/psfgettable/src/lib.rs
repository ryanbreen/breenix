//! psfgettable(1): write a console font's Unicode table as text.
#![forbid(unsafe_code)]
use bu_psf::tool::{about, Job, NewTable, Request, Tool};
use std::{ffi::OsString, process::ExitCode};

const TOOL: Tool = Tool {
    name: "psfgettable",
    version: env!("CARGO_PKG_VERSION"),
    help: "Usage: psfgettable infont [outtable]
Write the Unicode table of the console font INFONT to OUTTABLE, or to
standard output, as text that psfaddtable reads.

INFONT may be -, standard input, and OUTTABLE -, standard output.

  -h, --help     show this help
  -V, --version  show the version",
};

fn request(args: Vec<OsString>) -> Request {
    if let Some(request) = about(&args) {
        return request;
    }
    let mut args = args.into_iter();
    let (Some(font), out, None) = (args.next(), args.next(), args.next()) else {
        return Request::Usage;
    };
    Request::Run(Job {
        font,
        table: NewTable::Keep,
        font_out: None,
        table_out: Some(out.unwrap_or_else(|| "-".into())),
    })
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    TOOL.answer(request(argv.skip(1).collect()))
}
