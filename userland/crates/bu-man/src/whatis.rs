//! The NAME section of a page (lexgrog(1), "NAME section"): one or more names,
//! a dash, and a summary. The accepted forms are recorded in lexgrog's suite.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub summary: String,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Page {
    pub entries: Vec<Entry>,
    /// One letter for each preprocessor whose macros follow the NAME
    /// section, in the order man(1) runs them.
    pub filters: String,
}

// The section's title in the languages the reference recognizes, found by
// giving it each word. A title may also be capitalized instead of upper case.
const TITLES: &[&str] = &[
    "NAME",
    "NAMN",
    "NAVN",
    "BEZEICHNUNG",
    "NOME",
    "NAAM",
    "NAZWA",
    "NIMI",
    "NÉV",
    "JMÉNO",
    "JMENO",
    "NÁZEV",
    "MENO",
    "ИМЯ",
    "НАЗВАНИЕ",
    "НАЗВА",
    "ИМЕ",
    "名前",
    "名称",
    "名稱",
    "名字",
    "이름",
    "명칭",
    "NAZIV",
    "IME",
    "NUME",
    "TÊN",
    "NOMBRE",
    "NOM",
    "NAMA",
    "İSİM",
    "AD",
    "NOMO",
    "PAVADINIMAS",
];

fn is_title(title: &str) -> bool {
    TITLES.iter().any(|&t| {
        let mut letters = t.chars();
        t == title
            || letters.next().is_some_and(|first| {
                title.strip_prefix(first).is_some_and(|rest| {
                    !rest.is_empty() && rest.chars().eq(letters.flat_map(char::to_lowercase))
                })
            })
    })
}

/// The title of a section heading, which may be on the next line.
fn heading(line: &str) -> Option<&str> {
    [".SH", ".Sh", ".SS", ".sh"].iter().find_map(|request| {
        line.strip_prefix(request)
            .filter(|rest| rest.is_empty() || rest.starts_with([' ', '\t']))
            .map(str::trim)
    })
}

fn is_comment(line: &str) -> bool {
    line.starts_with(".\\\"") || line.starts_with("'\\\"")
}

/// The text before an unescaped `\"`.
fn without_comment(text: &str) -> &str {
    let mut escaped = false;
    for (i, c) in text.char_indices() {
        if escaped && c == '"' {
            return &text[..i - 1];
        }
        escaped = c == '\\' && !escaped;
    }
    text
}

/// Read the NAME section of a page's source.
pub fn manual(text: &str) -> Page {
    // An escaped newline joins two lines.
    let joined = text.replace("\\\n", "");
    let mut lines = joined.lines();
    let mut page = Page::default();
    loop {
        let Some(line) = lines.next() else {
            return page;
        };
        let Some(mut title) = heading(line) else {
            continue;
        };
        if title.is_empty() {
            title = lines.next().unwrap_or_default().trim();
        }
        let title = title
            .strip_prefix('"')
            .and_then(|t| t.strip_suffix('"'))
            .unwrap_or(title);
        if is_title(title) {
            break;
        }
    }
    // Each line break or paragraph starts another entry.
    let mut parts = vec![String::new()];
    let mut started = false;
    for line in lines.by_ref() {
        if is_comment(line) {
            continue;
        }
        let mut dash = "";
        let text = if let Some(request) = line.strip_prefix('.') {
            let end = request.find([' ', '\t']).unwrap_or(request.len());
            let (name, rest) = request.split_at(end);
            if heading(line).is_some() {
                break;
            }
            match name {
                "B" | "I" | "R" | "SM" | "SB" | "BR" | "BI" | "IB" | "IR" | "RB" | "RI" | "Nm" => {
                    rest
                }
                "Nd" => {
                    dash = "\\- ";
                    rest
                }
                "br" | "PP" | "P" | "LP" => {
                    if started {
                        parts.push(String::new());
                    }
                    continue;
                }
                "IX" => continue,
                _ if !started => continue,
                _ => break,
            }
        } else if line.trim().is_empty() {
            if started {
                break;
            }
            continue;
        } else {
            line
        };
        let part = parts.last_mut().unwrap();
        part.push(' ');
        part.push_str(dash);
        part.push_str(without_comment(text).trim());
        started = true;
    }
    for part in &parts {
        page.entries
            .extend(entries(&spaces(&without_fonts(part)), true));
    }
    let filters: [(char, &[&str]); 5] = [
        ('t', &[".TS"]),
        ('e', &[".EQ"]),
        ('p', &[".PS"]),
        ('g', &[".G1"]),
        ('r', &[".[", ".R1"]),
    ];
    for (letter, macros) in filters {
        if lines
            .clone()
            .any(|line| macros.iter().any(|m| line.starts_with(m)))
        {
            page.filters.push(letter);
        }
    }
    page
}

/// Read the NAME section of a formatted page.
pub fn formatted(text: &str) -> Page {
    let text = plain(text);
    let mut lines = text.lines();
    if !lines.any(|line| is_title(line.trim_end())) {
        return Page::default();
    }
    let mut section = String::new();
    for line in lines {
        let text = line.trim();
        if text.is_empty() || !line.starts_with([' ', '\t']) {
            if section.is_empty() && text.is_empty() {
                continue;
            }
            break;
        }
        // A word divided at the end of a line is whole again.
        if section.ends_with('-') && !section.ends_with(" -") {
            section.pop();
        } else {
            section.push(' ');
        }
        section.push_str(text);
    }
    Page {
        entries: entries(&spaces(&section), false),
        filters: String::new(),
    }
}

/// Formatted text without its overstrikes and SGR sequences.
fn plain(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '\u{8}' => {
                out.pop();
            }
            '\u{1b}' => {
                chars.by_ref().find(char::is_ascii_alphabetic);
            }
            _ => out.push(c),
        }
    }
    out
}

/// One space for each run of space, tab, and unbreakable space.
fn spaces(text: &str) -> String {
    let text = text
        .replace("\\ ", " ")
        .replace("\\~", " ")
        .replace("\\0", " ");
    text.split_ascii_whitespace().collect::<Vec<_>>().join(" ")
}

const ESCAPED_DASHES: &[&str] = &[
    "\\-", "\\(hy", "\\(mi", "\\(em", "\\(en", "\\[hy]", "\\[mi]", "\\[em]", "\\[en]",
];

/// Where the dash starts and the summary begins. An escaped dash needs a
/// space on one side, and a plain one on both.
fn separator(text: &str, source: bool) -> Option<(usize, usize)> {
    text.char_indices().find_map(|(i, c)| {
        let before = i == 0 || text[..i].ends_with(' ');
        let closed = |end: usize| text[end..].starts_with(' ') || end == text.len();
        if c == '\\' && source {
            let end = i + ESCAPED_DASHES
                .iter()
                .find(|d| text[i..].starts_with(**d))?
                .len();
            (before || closed(end)).then_some((i, end))
        } else if c == '-' && before {
            let end = i + if text[i..].starts_with("--") { 2 } else { 1 };
            closed(end).then_some((i, end))
        } else {
            None
        }
    })
}

fn entries(text: &str, source: bool) -> Vec<Entry> {
    let Some((start, end)) = separator(text, source) else {
        return vec![];
    };
    let clean = |s: &str| {
        if source {
            unescape(s.trim())
        } else {
            s.trim().to_owned()
        }
    };
    let summary = clean(&text[end..]);
    if summary.is_empty() {
        return vec![];
    }
    text[..start]
        .split(',')
        .map(|name| {
            let name = clean(name);
            name.strip_prefix('"')
                .and_then(|n| n.strip_suffix('"'))
                .map_or(name.clone(), str::to_owned)
        })
        .filter(|name| !name.is_empty() && !name.contains(char::is_whitespace))
        .map(|name| Entry {
            name,
            summary: summary.clone(),
        })
        .collect()
}

/// Take a one-letter, `(xx`, or `[name]` argument from the front of `text`.
fn argument<'a>(text: &mut &'a str) -> &'a str {
    let (value, rest) = if let Some(tail) = text.strip_prefix('[') {
        tail.split_once(']').unwrap_or((tail, ""))
    } else if let Some(tail) = text.strip_prefix('(') {
        let end = tail.char_indices().nth(2).map_or(tail.len(), |(i, _)| i);
        tail.split_at(end)
    } else {
        let end = text.char_indices().nth(1).map_or(text.len(), |(i, _)| i);
        text.split_at(end)
    };
    *text = rest;
    value
}

/// Text without its font and size changes, which may stand between a dash
/// and its spaces.
fn without_fonts(mut text: &str) -> String {
    let mut out = String::new();
    while let Some(i) = text.find('\\') {
        let (before, rest) = text.split_at(i);
        out.push_str(before);
        let code = rest[1..].chars().next();
        if let Some('f' | 's') = code {
            text = &rest[2..];
            if code == Some('s') {
                text = text.strip_prefix(['+', '-']).unwrap_or(text);
            }
            argument(&mut text);
        } else {
            let end = 1 + code.map_or(0, char::len_utf8);
            out.push_str(&rest[..end]);
            text = &rest[end..];
        }
    }
    out.push_str(text);
    out
}

/// Text without its groff(7) escape sequences.
fn unescape(mut text: &str) -> String {
    let mut out = String::new();
    while let Some(i) = text.find('\\') {
        out.push_str(&text[..i]);
        text = &text[i + 1..];
        let Some(code) = text.chars().next() else {
            break;
        };
        if code == '(' || code == '[' {
            let name = argument(&mut text);
            out.extend(glyph(name));
            continue;
        }
        text = &text[code.len_utf8()..];
        match code {
            '*' => out.push_str(match argument(&mut text) {
                "Aq" => "'",
                "lq" => "“",
                "rq" => "”",
                "R" => "®",
                "Tm" => "™",
                _ => "",
            }),
            'f' | 'n' | 'F' | 'm' | 'M' | 'g' | 'k' => {
                argument(&mut text);
            }
            's' => {
                text = text.strip_prefix(['+', '-']).unwrap_or(text);
                argument(&mut text);
            }
            '&' | '%' | '{' | '}' | '!' | '|' | '^' | 'c' | '/' | ',' | ':' | ')' => (),
            'e' | '\\' => out.push('\\'),
            'h' | 'v' | 'w' | 'l' | 'L' | 'o' | 'b' | 'D' | 'Z' | 'X' | 'A' | 'B' | 'C' | 'N'
            | 'H' | 'S' | 'x' | 'R'
                if text.starts_with('\'') =>
            {
                text = text[1..].split_once('\'').map_or("", |(_, rest)| rest);
            }
            _ => out.push(code),
        }
    }
    out.push_str(text);
    out
}

/// The character a groff_char(7) name stands for. The reference keeps the
/// letters, quotes, and dashes of a summary, and drops other symbols.
fn glyph(name: &str) -> Option<char> {
    if let Some(code) = name.strip_prefix('u').filter(|c| c.len() >= 4) {
        return char::from_u32(u32::from_str_radix(code, 16).ok()?);
    }
    Some(match name {
        "hy" | "mi" | "em" | "en" => '-',
        "aq" => '\'',
        "dq" => '"',
        "lq" => '“',
        "rq" => '”',
        "oq" => '‘',
        "cq" => '’',
        "ga" => '`',
        "rs" => '\\',
        "ss" => 'ß',
        "ae" => 'æ',
        "AE" => 'Æ',
        "oe" => 'œ',
        "OE" => 'Œ',
        "/o" => 'ø',
        "/O" => 'Ø',
        "/l" => 'ł',
        "/L" => 'Ł',
        "-D" => 'Ð',
        "Sd" => 'ð',
        "TP" => 'Þ',
        "Tp" => 'þ',
        _ => return accented(name),
    })
}

/// An accent character and a letter, as in `\(:u`.
fn accented(name: &str) -> Option<char> {
    let mut parts = name.chars();
    let (accent, letter, None) = (parts.next()?, parts.next()?, parts.next()) else {
        return None;
    };
    let (letters, composed) = match accent {
        '\'' => ("AEIOUYaeiouyCc", "ÁÉÍÓÚÝáéíóúýĆć"),
        '`' => ("AEIOUaeiou", "ÀÈÌÒÙàèìòù"),
        '^' => ("AEIOUaeiou", "ÂÊÎÔÛâêîôû"),
        '~' => ("ANOano", "ÃÑÕãñõ"),
        ':' => ("AEIOUYaeiouy", "ÄËÏÖÜŸäëïöüÿ"),
        'o' => ("Aa", "Åå"),
        ',' => ("Cc", "Çç"),
        'v' => ("SZsz", "ŠŽšž"),
        _ => return None,
    };
    let index = letters.chars().position(|c| c == letter)?;
    composed.chars().nth(index)
}
