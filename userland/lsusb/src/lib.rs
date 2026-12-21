//! lsusb(8). The descriptor files carry the wire data. The K20 inventory
//! adds topology, driver bindings and strings without control transfers.
#![forbid(unsafe_code)]
mod descriptors;
mod inventory;

use bu_opt::{Arg::Flag, Spec};
use inventory::Device;
use std::{
    collections::BTreeMap,
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

const HELP: &str = "Usage: lsusb [-v] [-t]
List USB devices by bus and address. Breenix has no usb.ids database.
Device strings come from the hardware.
  -v, --verbose   show descriptors, or add IDs to the tree
  -t, --tree      group active interfaces by bus and port
";

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let diag = bu_diag::Diagnostics("lsusb");
    let args: Vec<_> = argv.skip(1).collect();
    let flags = match bu_opt::parse_native(
        &[
            Spec::new("tree", Some('t'), Flag),
            Spec::new("verbose", Some('v'), Flag),
            Spec::new("help", Some('h'), Flag),
            Spec::new("version", Some('V'), Flag),
        ],
        &args,
        false,
        |_| false,
    ) {
        Ok(p) => p,
        Err(msg) => {
            let _ = io::stderr()
                .lock()
                .write_all(&[b"lsusb: " as &[u8], msg.as_encoded_bytes(), b"\n"].concat());
            return ExitCode::FAILURE;
        }
    };
    let has = |name| flags.options.iter().any(|o| o.name == name);
    if has("help") {
        return diag.report_help(HELP, 0);
    }
    if has("version") {
        return diag.report_version(env!("CARGO_PKG_VERSION"), 0);
    }
    if !flags.operands.is_empty() {
        return diag.error("unexpected operand", 1);
    }
    let root = PathBuf::from(env::var_os("BREENIX_BUS_ROOT").unwrap_or_else(|| "/".into()));
    let verbose = has("verbose");
    let mut status = 0;
    let result = bu_diag::stdout(|out| {
        let text = fs::read(root.join("proc/bus/usb/devices"))?;
        let devices = inventory::parse(&text)?;
        if has("tree") {
            return inventory::tree(out, devices, verbose);
        }
        let paths = addresses(&root.join("dev/bus/usb"))?;
        // bcapture --linux, usbutils 018: empty list exits 1, empty tree 0.
        if paths.is_empty() {
            status = 1
        }
        for ((bus, number), path) in paths {
            let raw = fs::read(path)?;
            let (device, configs) = descriptors::device(&raw).ok_or_else(|| {
                io::Error::other(format!(
                    "invalid USB descriptors for bus {bus:03} device {number:03}"
                ))
            })?;
            let meta = devices
                .iter()
                .find(|d| d.bus == bus && d.number == number && d.ids == device[8..12]);
            let strings = meta.map_or([&[][..]; 3], |d| d.strings);
            if verbose {
                writeln!(out)?
            }
            write!(
                out,
                "Bus {bus:03} Device {number:03}: ID {:02x}{:02x}:{:02x}{:02x} ",
                device[9], device[8], device[11], device[10]
            )?;
            out.write_all(strings[0])?;
            // usbutils 018 preserves both fields even when either is empty.
            write!(out, " ")?;
            out.write_all(strings[1])?;
            writeln!(out)?;
            if verbose {
                if let Some(label) = meta.and_then(Device::speed_label) {
                    writeln!(out, "Negotiated speed: {label}")?;
                }
                descriptors::dump(
                    out,
                    device,
                    configs,
                    strings,
                    meta.is_some_and(Device::superspeed),
                )?
            }
        }
        Ok(())
    });
    diag.finish(result, status)
}

// K20 /dev/bus/usb uses three decimal digits for bus and device.
fn addresses(root: &Path) -> io::Result<BTreeMap<(u16, u16), PathBuf>> {
    let number = |entry: &fs::DirEntry| {
        let name = entry.file_name();
        let s = name.to_str()?;
        (s.len() == 3 && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse::<u16>().ok())
            .flatten()
    };
    let mut paths = BTreeMap::new();
    for bus in fs::read_dir(root)? {
        let bus = bus?;
        let Some(id) = number(&bus) else { continue };
        for entry in fs::read_dir(bus.path())? {
            let entry = entry?;
            if let Some(n) = number(&entry) {
                paths.insert((id, n), entry.path());
            }
        }
    }
    Ok(paths)
}
