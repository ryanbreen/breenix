//! Turn one operand into its description.
use crate::{inside, Inside, Settings};
use bu_magic::{Input, Report};
use std::{
    ffi::OsStr,
    fs::{self, File, FileTimes, Metadata},
    io::{self, Read, Seek},
    os::{
        fd::AsFd,
        unix::{
            ffi::{OsStrExt, OsStringExt},
            fs::{FileExt, FileTypeExt, MetadataExt},
        },
    },
};

/// The text, and whether this operand makes the command fail.
pub fn describe(settings: &Settings, name: &OsStr) -> (Vec<u8>, bool) {
    let shown: &[u8] = if name == "-" {
        b"/dev/stdin"
    } else {
        name.as_bytes()
    };
    let failure = |before: &str, e: &io::Error| {
        let after = format!("' ({})", bu_diag::file_error(e));
        [before.as_bytes(), b" `", shown, after.as_bytes()].concat()
    };
    if name == "-" {
        return match standard_input(settings) {
            Ok(text) => (text, false),
            Err(e) => (failure("ERROR: cannot read", &e), true),
        };
    }
    let metadata = if settings.follow {
        fs::metadata(name)
    } else {
        fs::symlink_metadata(name)
    };
    let metadata = match metadata {
        Ok(metadata) => metadata,
        Err(e) if settings.strict => return (failure("ERROR: cannot stat", &e), true),
        Err(e) => return (failure("cannot open", &e), false),
    };
    if let Some(text) = special(settings, name, &metadata) {
        return (text, false);
    }
    let file = match File::open(name) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            return (unreadable(name, &metadata), false)
        }
        Err(e) => return (failure("cannot open", &e), false),
    };
    let result = contents(settings, &file, &metadata);
    // Reading moved the access time. Putting it back is a courtesy that a
    // read-only file system or another owner can refuse.
    if settings.keep_time {
        if let Ok(time) = metadata.accessed() {
            let _ = file.set_times(FileTimes::new().set_accessed(time));
        }
    }
    match result {
        Ok(text) => (text, false),
        Err(e) => (failure("ERROR: cannot read", &e), true),
    }
}

fn standard_input(settings: &Settings) -> io::Result<Vec<u8>> {
    let mut file = File::from(io::stdin().as_fd().try_clone_to_owned()?);
    let metadata = file.metadata()?;
    // Offsets count from the start of the file, so a reader that begins later
    // is a stream.
    if metadata.is_file() && file.stream_position()? == 0 {
        // A second - describes the same file again.
        let text = contents(settings, &file, &metadata);
        file.rewind()?;
        return text;
    }
    let head = head(&file, settings)?;
    Ok(identify(settings, &head, None, None, None))
}

fn head(file: &File, settings: &Settings) -> io::Result<Vec<u8>> {
    let mut head = Vec::new();
    file.take(settings.limits.bytes as u64)
        .read_to_end(&mut head)?;
    Ok(head)
}

fn contents(settings: &Settings, file: &File, metadata: &Metadata) -> io::Result<Vec<u8>> {
    let head = head(file, settings)?;
    // Generated files report no size.
    let size = Some(metadata.len()).filter(|&n| metadata.is_file() && n != 0);
    let read_at = |offset, buffer: &mut [u8]| file.read_exact_at(buffer, offset);
    Ok(identify(
        settings,
        &head,
        size,
        Some(&read_at),
        Some(metadata),
    ))
}

type ReadAt<'a> = dyn Fn(u64, &mut [u8]) -> io::Result<()> + 'a;

fn identify(
    settings: &Settings,
    head: &[u8],
    size: Option<u64>,
    read_at: Option<&ReadAt>,
    metadata: Option<&Metadata>,
) -> Vec<u8> {
    let report = |head: &[u8], size, read_at| {
        let input = Input {
            head,
            size,
            read_at,
        };
        bu_magic::identify(&input, settings.tests, &settings.limits)
    };
    let look = settings.inside != Inside::No && settings.compressed;
    let Some(unpacked) = look
        .then(|| inside::unpack(head, settings.limits.bytes))
        .flatten()
    else {
        let outer = report(head, size, read_at);
        return prefixed(settings, metadata, &outer, render(settings, &outer));
    };
    let mut text = match unpacked {
        Ok(bytes) => {
            let mut inner = report(&bytes, None, None);
            // There is no file here, so an empty stream has no inode type.
            for found in &mut inner.matches {
                if found.mime == "inode/x-empty" {
                    found.mime = "application/x-empty";
                }
            }
            prefixed(settings, metadata, &inner, render(settings, &inner))
        }
        Err(reason) if settings.mime_type => {
            let reason = reason.replace(": ", "-").replace(' ', "-");
            format!("application/x-decompression-error-{reason}").into_bytes()
        }
        Err(_) if settings.charset => b"binary".to_vec(),
        Err(reason) => format!("ERROR:[{reason}]").into_bytes(),
    };
    if settings.inside == Inside::Report {
        let outer = render(settings, &report(head, None, None));
        match (settings.mime_type, settings.charset) {
            (true, true) => text.extend([b" compressed-encoding=", &outer[..]].concat()),
            (false, false) => text.extend([b" (", &outer[..], b")"].concat()),
            _ => {}
        }
    }
    text
}

fn mime(settings: &Settings, kind: &[u8], charset: &str) -> Vec<u8> {
    match (settings.mime_type, settings.charset) {
        (true, true) => [kind, b"; charset=", charset.as_bytes()].concat(),
        (true, false) => kind.to_vec(),
        _ => charset.as_bytes().to_vec(),
    }
}

fn render(settings: &Settings, report: &Report) -> Vec<u8> {
    let first = &report.matches[0];
    let shown = if settings.keep_going {
        &report.matches[..]
    } else {
        std::slice::from_ref(first)
    };
    if settings.mime_type || settings.charset {
        let kinds: Vec<_> = shown.iter().map(|found| found.mime.as_bytes()).collect();
        return mime(settings, &kinds.join(&b"\n- "[..]), report.charset);
    }
    if settings.apple {
        return Some(first.apple)
            .filter(|s| !s.is_empty())
            .unwrap_or("UNKNUNKN")
            .into();
    }
    if settings.extension {
        return Some(first.extensions)
            .filter(|s| !s.is_empty())
            .unwrap_or("???")
            .into();
    }
    let texts: Vec<_> = shown.iter().map(|found| &found.description[..]).collect();
    texts.join(&b"\n- "[..])
}

impl Settings {
    /// Whether answers are sentences. The other forms have no room for modes.
    fn prose(&self) -> bool {
        !(self.mime_type || self.charset || self.apple || self.extension)
    }
}

/// The set-user-ID, set-group-ID, and sticky bits, as words.
fn modes(settings: &Settings, metadata: Option<&Metadata>) -> String {
    let mode = metadata
        .filter(|_| settings.prose())
        .map_or(0, |m| m.mode());
    let words = [(0o4000, "setuid"), (0o2000, "setgid"), (0o1000, "sticky")];
    let words = words.iter().filter(|(bit, _)| mode & bit != 0);
    words.map(|(_, word)| *word).collect::<Vec<_>>().join(", ")
}

fn prefixed(
    settings: &Settings,
    metadata: Option<&Metadata>,
    report: &Report,
    text: Vec<u8>,
) -> Vec<u8> {
    let modes = modes(settings, metadata);
    if modes.is_empty() {
        return text;
    }
    // The reference writes a comma before text, but not before a format.
    let join = if report.plain_text {
        " , "
    } else if report.matches[0].description == b"empty" {
        ", "
    } else {
        " "
    };
    [modes.as_bytes(), join.as_bytes(), &text].concat()
}

/// What the file system alone can tell. Otherwise the contents decide.
fn special(settings: &Settings, name: &OsStr, metadata: &Metadata) -> Option<Vec<u8>> {
    let kind = metadata.file_type();
    let device = |name| {
        let (major, minor) = bu_mount::device(metadata.rdev());
        format!("{name} special ({major}/{minor})")
    };
    let (text, mime_type) = if kind.is_dir() {
        ("directory".into(), "inode/directory")
    } else if kind.is_symlink() {
        return Some(link(settings, name));
    } else if kind.is_fifo() {
        ("fifo (named pipe)".into(), "inode/fifo")
    } else if kind.is_socket() {
        ("socket".into(), "inode/socket")
    } else if kind.is_char_device() && !settings.devices {
        (device("character"), "inode/chardevice")
    } else if kind.is_block_device() && !settings.devices {
        (device("block"), "inode/blockdevice")
    } else {
        return None;
    };
    Some(if settings.mime_type || settings.charset {
        mime(settings, mime_type.as_bytes(), "binary")
    } else if let Some(unknown) = no_code(settings) {
        unknown
    } else {
        let mut modes = modes(settings, Some(metadata));
        if !modes.is_empty() {
            modes.push_str(", ");
        }
        (modes + &text).into_bytes()
    })
}

fn no_code(settings: &Settings) -> Option<Vec<u8>> {
    match settings {
        Settings { apple: true, .. } => Some(b"UNKNUNKN".to_vec()),
        Settings {
            extension: true, ..
        } => Some(b"???".to_vec()),
        _ => None,
    }
}

fn link(settings: &Settings, name: &OsStr) -> Vec<u8> {
    let broken = fs::metadata(name).is_err();
    if settings.mime_type && broken {
        return b"inode/symlink".to_vec();
    }
    if settings.mime_type || settings.charset {
        return mime(settings, b"inode/symlink", "binary");
    }
    if let Some(unknown) = no_code(settings) {
        return unknown;
    }
    let target = match fs::read_link(name) {
        Ok(target) => target.into_os_string().into_vec(),
        Err(e) => return format!("unreadable symlink ({})", bu_diag::file_error(&e)).into(),
    };
    let words: &[u8] = if broken {
        b"broken symbolic link to "
    } else {
        b"symbolic link to "
    };
    [words, &target].concat()
}

fn unreadable(name: &OsStr, metadata: &Metadata) -> Vec<u8> {
    // access(2): 2 asks about writing, and 1 about execution.
    let allowed = |mode| bu_sys::check_access(name.as_bytes(), mode).is_ok();
    let mut text = String::new();
    for (holds, word) in [
        (allowed(2), "writable, "),
        (allowed(1), "executable, "),
        (metadata.is_file(), "regular file, "),
    ] {
        if holds {
            text.push_str(word);
        }
    }
    (text + "no read permission").into_bytes()
}
