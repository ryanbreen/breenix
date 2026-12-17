#![forbid(unsafe_code)]

//! Deterministic common archives per Solaris ar(3HEAD), with ELF gABI §5 symbols.

// btest admits only userland and libs packages. Compile the same std-only
// module here without adding an outside package to the self-host lockfile.
#[path = "../../../userland/crates/bu-ar/src/lib.rs"]
mod command;

use bobj::ar::{self, IndexEntry};
use bobj::elf::{Elf, ET_REL, SHN_UNDEF, STB_GLOBAL, STB_WEAK};
use command::{Error, Member};
use std::ffi::OsString;
use std::fs::File;
use std::path::Path;
use std::process::ExitCode;

fn encode(path: &Path, archive: &mut Option<File>, members: &[Member]) -> Result<Vec<u8>, Error> {
    let mut data = Vec::with_capacity(members.len());
    for m in members {
        let mut bytes = Vec::new();
        m.copy(archive, &mut bytes)?;
        data.push(bytes);
    }
    let mut index = Vec::new();
    for (member, bytes) in data.iter().enumerate() {
        if !bytes.starts_with(b"\x7fELF") {
            continue;
        }
        let result = (|| {
            let file = Elf::parse(bytes)?;
            if file.header().file_type != ET_REL {
                return Err(bobj::Error {
                    offset: 16,
                    message: "expected an ELF relocatable archive member",
                });
            }
            if let Some(symbols) = file.static_symbols()? {
                for i in 1..symbols.len() {
                    let symbol = symbols.get(i)?;
                    if matches!(symbol.binding, STB_GLOBAL | STB_WEAK)
                        && symbol.section != SHN_UNDEF
                        && !symbol.name.is_empty()
                    {
                        index.push(IndexEntry {
                            name: symbol.name,
                            member,
                        });
                    }
                }
            }
            Ok(())
        })();
        result.map_err(|error| {
            let label = [
                path.as_os_str().as_encoded_bytes(),
                b"(",
                &members[member].name,
                b")",
            ]
            .concat();
            Error::at(&label, &error.to_string())
        })?;
    }
    let contents: Vec<_> = members
        .iter()
        .zip(&data)
        .map(|(entry, bytes)| (entry.name.as_slice(), bytes.as_slice()))
        .collect();
    ar::write(&contents, &index)
        .map_err(|error| Error::at(path.as_os_str().as_encoded_bytes(), &error.to_string()))
}

pub fn run(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = args.into_iter().collect();
    if let [operation, archive, inputs @ ..] = args.as_slice() {
        let operation = operation.as_encoded_bytes();
        let operation = operation.strip_prefix(b"-").unwrap_or(operation);
        let replace = matches!(operation, b"r" | b"rc" | b"rs" | b"rcs");
        // Preserve the E25 index (even when empty), special header modes,
        // and odd-size padding for the original invocations. Separate
        // modifiers and long options belong to the extended command.
        if (replace || operation == b"s" && inputs.is_empty())
            && !archive.as_encoded_bytes().starts_with(b"-")
        {
            return command::run_with(args, Some(encode));
        }
    }
    command::run(args)
}
