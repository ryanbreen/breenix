#![forbid(unsafe_code)]
use std::io::{Read, Result, Seek, SeekFrom, Write};
fn main() -> Result<()> {
    let mut f = std::fs::OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .open("disk")?;
    f.set_len(4 << 20)?;

    use bu_ext2::{check, format, Format, Mode};
    format(
        &mut f,
        Format {
            size: 1024,
            blocks: 4096,
            count: Some(128),
            percent: 5.,
            label: b"CHECK",
            uuid: bu_uuid::Uuid([1; 16]),
            time: 1700000000,
        },
    )?;
    let mut byte = [0; 1];
    let off = 3 * 1024;
    f.seek(SeekFrom::Start(off))?;
    f.read_exact(&mut byte)?;
    let original = byte;
    byte[0] &= !1;
    f.seek(SeekFrom::Start(off))?;
    f.write_all(&byte)?;
    for (mode, want) in [(Mode::Read, byte), (Mode::Preen, original)] {
        let report = check(&mut f, true, mode, 1700000001, |_| {
            panic!("unexpected prompt")
        })?;
        assert_eq!(report.errors, mode == Mode::Read);
        assert_eq!(report.modified, mode == Mode::Preen);
        f.seek(SeekFrom::Start(off))?;
        f.read_exact(&mut byte)?;
        assert_eq!(byte, want)
    }

    Ok(())
}
