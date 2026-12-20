//! Interpreter files: `#!`, an interpreter, and at most one argument string,
//! as in execve(2) under "Interpreter scripts".
use crate::{text::Text, Match};

/// Where the words "ASCII text" go in the description of a script.
enum Style {
    /// POSIX shell script, ASCII text executable
    Kind,
    /// Node.js script executable, ASCII text
    Executable,
    /// Perl script text executable
    Bare,
}

/// The interpreter's own name decides, in any directory.
fn known(name: &[u8]) -> Option<(&'static str, &'static str, Style)> {
    const SHELL: &str = "text/x-shellscript";
    // python3.11 and lua5.4 are versions of python and lua.
    let stem = name.trim_ascii_end();
    let end = stem.iter().rposition(|b| !b.is_ascii_digit() && *b != b'.');
    let stem = &stem[..end.map_or(0, |i| i + 1)];
    Some(match stem {
        b"sh" => ("POSIX shell", SHELL, Style::Kind),
        b"bash" => ("Bourne-Again shell", SHELL, Style::Kind),
        b"dash" => ("Dash shell", SHELL, Style::Kind),
        b"ksh" => ("Korn shell", SHELL, Style::Kind),
        b"csh" => ("C shell", SHELL, Style::Kind),
        b"tcsh" => ("Tenex C shell", SHELL, Style::Kind),
        b"zsh" => ("Paul Falstad's zsh", SHELL, Style::Kind),
        b"ash" => ("Neil Brown's ash", SHELL, Style::Kind),
        b"fish" => ("fish shell", SHELL, Style::Kind),
        b"python" => ("Python", "text/x-script.python", Style::Kind),
        b"ruby" => ("Ruby", "text/x-ruby", Style::Kind),
        b"awk" => ("awk", "text/x-awk", Style::Kind),
        b"gawk" => ("GNU awk", "text/x-gawk", Style::Kind),
        b"nawk" => ("new awk", "text/x-nawk", Style::Kind),
        b"lua" => ("Lua", "text/x-lua", Style::Kind),
        b"php" => ("PHP", "text/x-php", Style::Kind),
        b"tclsh" | b"wish" => ("Tcl/Tk", "text/x-tcl", Style::Kind),
        b"node" | b"nodejs" => ("Node.js", "application/javascript", Style::Executable),
        b"perl" => ("Perl", "text/x-perl", Style::Bare),
        _ => return None,
    })
}

fn word(line: &[u8]) -> (&[u8], &[u8]) {
    let end = line.iter().position(|b| matches!(b, b' ' | b'\t'));
    let (word, rest) = line.split_at(end.unwrap_or(line.len()));
    (word, rest.trim_ascii_start())
}
fn basename(path: &[u8]) -> &[u8] {
    path.rsplit(|&b| b == b'/').next().unwrap_or_default()
}

/// The best description, and the general one when they differ.
pub fn identify(head: &[u8], text: Option<&Text>) -> Vec<Match> {
    let body = head.strip_prefix(b"\xef\xbb\xbf").unwrap_or(head);
    let Some(line) = body.strip_prefix(b"#!") else {
        return Vec::new();
    };
    let end = line.iter().position(|b| matches!(b, b'\n' | b'\r'));
    let mut command = line[..end.unwrap_or(line.len())].trim_ascii();
    let (path, rest) = word(command);
    let mut name = basename(path);
    if name == b"env" && !rest.is_empty() {
        // env(1) looks the program up. Its -S splits the words that follow.
        command = rest;
        name = match word(rest) {
            (b"-S", rest) => basename(word(rest).0),
            (word, _) => basename(word),
        };
    }

    let mut general = Match::new([b"a ", command, b" script"].concat(), "text/plain");
    match text {
        Some(text) => {
            let notes = format!(", {}", text.describe(true));
            general.description.extend(notes.into_bytes());
        }
        None => {
            general.description.extend(b" executable (binary data)");
            general.mime = "application/octet-stream";
        }
    }
    let Some((language, mime, style)) = known(name) else {
        return vec![general];
    };
    let description = match (style, text) {
        (Style::Bare, _) => format!("{language} script text executable"),
        (_, None) => format!("{language} script executable (binary data)"),
        (Style::Kind, Some(text)) => format!("{language} script, {}", text.describe(true)),
        (Style::Executable, Some(text)) => {
            format!("{language} script executable, {}", text.describe(false))
        }
    };
    vec![Match::new(description, mime), general]
}
