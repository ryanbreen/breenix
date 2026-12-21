//! Native compiled locale records. Keys and values are length-prefixed
//! bytes. Reject foreign archives so an update never overwrites one.
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs,
    io::{self, Read, Write},
    path::Path,
};

pub const CATEGORIES: &[&str] = &[
    "LC_CTYPE",
    "LC_NUMERIC",
    "LC_TIME",
    "LC_COLLATE",
    "LC_MONETARY",
    "LC_MESSAGES",
    "LC_PAPER",
    "LC_NAME",
    "LC_ADDRESS",
    "LC_TELEPHONE",
    "LC_MEASUREMENT",
    "LC_IDENTIFICATION",
];

pub type Values = BTreeMap<Vec<u8>, Vec<u8>>;
pub type Database = BTreeMap<Vec<u8>, Values>;

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid Wonderland locale data")
}

pub fn encode(db: &Database, big: bool) -> io::Result<Vec<u8>> {
    let mut data = b"WLOC\x01".to_vec();
    data.push(u8::from(big));
    let mut field = |s: &[u8]| -> io::Result<()> {
        let n = u32::try_from(s.len()).map_err(|_| invalid())?;
        data.extend(if big {
            n.to_be_bytes()
        } else {
            n.to_le_bytes()
        });
        data.extend(s);
        Ok(())
    };
    for (section, values) in db {
        field(section)?;
        for (k, v) in values {
            field(k)?;
            field(v)?;
        }
        field(&[])?;
    }
    check_size(data.len())?;
    Ok(data)
}

pub fn decode(bytes: &[u8]) -> io::Result<Database> {
    let (&big, mut data) = bytes
        .strip_prefix(b"WLOC\x01")
        .and_then(|s| s.split_first())
        .ok_or_else(invalid)?;
    if big > 1 {
        return Err(invalid());
    }
    let field = |data: &mut &[u8]| -> io::Result<Vec<u8>> {
        let (len, tail) = data.split_first_chunk::<4>().ok_or_else(invalid)?;
        let size = if big == 1 {
            u32::from_be_bytes(*len)
        } else {
            u32::from_le_bytes(*len)
        };
        let (s, tail) = tail.split_at_checked(size as usize).ok_or_else(invalid)?;
        *data = tail;
        Ok(s.to_vec())
    };
    let mut db = Database::new();
    while !data.is_empty() {
        let section = field(&mut data)?;
        let mut values = Values::new();
        loop {
            let key = field(&mut data)?;
            if key.is_empty() {
                break;
            }
            values.insert(key, field(&mut data)?);
        }
        db.insert(section, values);
    }
    Ok(db)
}

const MAX_BYTES: u64 = 64 * 1024 * 1024;

fn check_size(len: usize) -> io::Result<()> {
    if len as u64 > MAX_BYTES {
        return Err(io::Error::other("locale input too large"));
    }
    Ok(())
}

pub fn bounded(reader: impl Read) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    reader.take(MAX_BYTES + 1).read_to_end(&mut data)?;
    check_size(data.len())?;
    Ok(data)
}

pub fn read_bytes(path: impl AsRef<Path>) -> io::Result<Vec<u8>> {
    bounded(fs::File::open(path)?)
}

pub fn read(path: &Path) -> io::Result<Database> {
    match read_bytes(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Database::new()),
        res => decode(&res?),
    }
}

pub fn save(path: &Path, db: &Database, big: bool) -> io::Result<()> {
    let data = encode(db, big)?;
    let tmp = path.with_file_name(format!(".wloc.{}", std::process::id()));
    let mut out = fs::File::create_new(&tmp)?;
    let result = out.write_all(&data).and_then(|_| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

pub fn filename(category: &str) -> &str {
    if category == "LC_MESSAGES" {
        "LC_MESSAGES/SYS_LC_MESSAGES"
    } else {
        category
    }
}

pub const SYSTEM: &str = "/usr/lib/locale";
pub const ARCHIVE: &str = if cfg!(target_os = "breenix") {
    "locale-archive"
} else {
    "wonderland-locale-archive"
};

pub fn load(name: &OsStr, category: &str, archive: &Database) -> Values {
    if name == "." || name == ".." || name.as_encoded_bytes().contains(&b'/') || name.is_empty() {
        return Values::new();
    }
    let search = std::env::var_os("LOCPATH");
    if search.is_none() {
        if let Some(bytes) = archive
            .get(name.as_encoded_bytes())
            .and_then(|db| db.get(category.as_bytes()))
        {
            return decode(bytes)
                .ok()
                .and_then(|mut db| db.remove(category.as_bytes()))
                .unwrap_or_default();
        }
    }
    let paths = search
        .iter()
        .flat_map(std::env::split_paths)
        .chain([SYSTEM.into()]);
    for dir in paths {
        if let Ok(mut data) = read(&dir.join(name).join(filename(category))) {
            if let Some(values) = data.remove(category.as_bytes()) {
                return values;
            }
        }
    }
    Values::new()
}
