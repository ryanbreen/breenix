//! swaplabel(8): show or change the label and UUID of a swap area
//! (`bu_swap`), in a file or on a disk node.
#![forbid(unsafe_code)]
use bu_opt::{Arg::*, Spec};
use bu_swap::Found;
use bu_uuid::Uuid;
use std::{
    ffi::{OsStr, OsString},
    fs::{File, OpenOptions},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
    process::ExitCode,
};

const NAME: &str = "swaplabel";
const HELP: &str = "Usage: swaplabel [options] device
Show or change the label or UUID of a swap area.

  -L, --label LABEL  give the area this label (at most 15 bytes)
  -U, --uuid UUID    give the area this UUID
  -h, --help         show this help and exit
  -V, --version      show the version and exit

With neither -L nor -U, show the area's label and UUID.
";

fn usage(err: &mut dyn Write, reason: impl std::fmt::Display) -> u8 {
    let _ = writeln!(err, "{NAME}: {reason}\nTry '{NAME} --help' for more information.");
    1
}

pub fn run(args: &[OsString], out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let table = [
        Spec::new("label", Some('L'), Required),
        Spec::new("uuid", Some('U'), Required),
        Spec::new("help", Some('h'), Flag),
        Spec::new("version", Some('V'), Flag),
    ];
    let (parsed, result) = bu_opt::getopt_partial(&table, args);
    let (mut label, mut uuid): (Option<&OsStr>, Option<&OsStr>) = (None, None);
    for option in &parsed.options {
        match option.name {
            "help" => {
                let _ = out.write_all(HELP.as_bytes());
                return 0;
            }
            "version" => {
                let _ = writeln!(out, "{}", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION")));
                return 0;
            }
            "label" => label = option.value,
            _ => uuid = option.value,
        }
    }
    if let Err(reason) = result {
        return usage(err, reason.to_string_lossy());
    }
    // Operands after the first are ignored, as the reference ignores them.
    let Some(device) = parsed.operands.first().map(Path::new) else {
        return usage(err, "no device specified");
    };
    let shown = device.display();
    let writing = label.is_some() || uuid.is_some();
    let opened = OpenOptions::new().read(true).write(writing).open(device);
    let mut file = match opened {
        Ok(file) => file,
        Err(e) => {
            let _ = writeln!(err, "{NAME}: {shown}: unable to probe device: {}", bu_diag::file_error(&e));
            return 1;
        }
    };
    match bu_swap::scan(&mut file, 0).map(|found| found.first().copied()) {
        Ok(Some(Found::Area { .. })) => {}
        Ok(Some(Found::Old { .. })) => {
            let _ = writeln!(err, "{NAME}: {shown}: unsupported swap version '0'");
            return 1;
        }
        Ok(_) => {
            let _ = writeln!(err, "{NAME}: {shown}: not a valid swap partition");
            return 1;
        }
        Err(e) => {
            let _ = writeln!(err, "{NAME}: {shown}: unable to probe device: {}", bu_diag::file_error(&e));
            return 1;
        }
    }
    if !writing {
        return show(&mut file, &shown, out, err);
    }
    let mut status = 0;
    if let Some(text) = uuid {
        // A UUID that does not parse is reported, and the label is still set.
        match Uuid::parse(text.as_bytes()) {
            Some(Uuid(bytes)) => {
                if let Err(e) = bu_swap::write_uuid(&mut file, &bytes) {
                    let _ = writeln!(err, "{NAME}: {shown}: failed to write UUID: {}", bu_diag::file_error(&e));
                    status = 1;
                }
            }
            None => {
                let _ = writeln!(err, "{NAME}: failed to parse UUID: {}", text.to_string_lossy());
            }
        }
    }
    if let Some(text) = label {
        let (stored, truncated) = bu_swap::label(text.as_bytes());
        if truncated {
            let kept = String::from_utf8_lossy(&stored[..bu_swap::LABEL_MAX]);
            let _ = writeln!(err, "{NAME}: label is too long. Truncating it to '{kept}'");
        }
        if let Err(e) = bu_swap::write_label(&mut file, &stored) {
            let _ = writeln!(err, "{NAME}: {shown}: failed to write label: {}", bu_diag::file_error(&e));
            status = 1;
        }
    }
    if let Err(e) = file.sync_all() {
        let _ = writeln!(err, "{NAME}: {shown}: {}", bu_diag::file_error(&e));
        status = 1;
    }
    status
}

fn show(file: &mut File, shown: &impl std::fmt::Display, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    match bu_swap::read_names(file) {
        Ok((uuid, label)) => {
            if !label.is_empty() {
                let _ = out.write_all(b"LABEL: ");
                let _ = out.write_all(&label);
                let _ = out.write_all(b"\n");
            }
            if uuid != [0; 16] {
                let _ = writeln!(out, "UUID:  {}", Uuid(uuid));
            }
            0
        }
        Err(e) => {
            let _ = writeln!(err, "{NAME}: {shown}: unable to probe device: {}", bu_diag::file_error(&e));
            1
        }
    }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    let status = run(&args, &mut io::stdout().lock(), &mut io::stderr().lock());
    if io::stdout().flush().is_err() {
        return ExitCode::FAILURE;
    }
    status.into()
}

#[cfg(test)]
mod tests;
