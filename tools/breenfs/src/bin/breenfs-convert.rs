use breenfs::{convert_journal, format::BLOCK_SIZE};
use std::fs::OpenOptions;
use std::path::Path;
use std::sync::Mutex;

#[path = "../image_device.rs"]
mod image_device;
use image_device::ImageDevice;

const USAGE: &str = "Usage: breenfs-convert IMAGE
Add the journal to an offline BreenFS v1 image in place.
Keep the image unmounted and under exclusive use during conversion.
A pre-#3604 kernel mounting a converted volume writable loses the commits since conversion if it finds an older v1 checkpoint.";

fn convert(path: &Path) -> Result<(), String> {
    let file = OpenOptions::new().read(true).write(true).open(path).map_err(|e| e.to_string())?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("IMAGE must be a regular file".into());
    }
    let device = ImageDevice {
        file: Mutex::new(file),
        blocks: meta.len() / BLOCK_SIZE as u64,
        written: Mutex::new(None),
    };
    let sb = convert_journal(&device)
        .map_err(|e| format!("conversion failed ({e:?})"))?
        .ok_or("no space for a contiguous 8 MiB journal")?;
    let journal = sb.journal().expect("converted volume has a journal");
    println!("Journal at block {} ({} blocks), checkpoint generation {}", journal.start, journal.blocks, sb.generation);
    Ok(())
}

fn main() {
    let mut args = std::env::args_os().skip(1);
    match (args.next(), args.next()) {
        (Some(arg), None) if arg == "--help" || arg == "-h" => println!("{USAGE}"),
        (Some(arg), None) if !arg.as_encoded_bytes().starts_with(b"-") => {
            let path = Path::new(&arg);
            if let Err(error) = convert(path) {
                eprintln!("breenfs-convert: {}: {error}", path.display());
                std::process::exit(1);
            }
        }
        _ => {
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    }
}
