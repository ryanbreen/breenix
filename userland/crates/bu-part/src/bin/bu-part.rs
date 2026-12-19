#![forbid(unsafe_code)]
use std::io::{Result, Seek, SeekFrom, Write};
fn main() -> Result<()> {
    let mut f = std::fs::OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .open("disk")?;
    f.set_len(4 << 20)?;

    use bu_part::{Partition, Table};
    let mut table = Table::new(8192, true)?;
    table.slots[0] = Some(Partition {
        start: 2048,
        size: 2048,
        boot: false,
        name: "Volume".into(),
        attributes: 0,
        kind: "0FC63DAF-8483-4772-8E79-3D69D8477DE4".into(),
        uuid: bu_part::random()?,
    });
    table.save(&mut f)?;
    let loaded = Table::load(&mut f)?.unwrap();
    assert_eq!(loaded.slots[0].as_ref().unwrap().name, "Volume");
    f.seek(SeekFrom::Start((8192 - 33) * 512 + 56))?;
    f.write_all(b"X")?;
    assert!(Table::load(&mut f).is_err());

    Ok(())
}
