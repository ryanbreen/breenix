//! Find the catalogs of one text domain, from "Locale Environment Variables",
//! "The LANGUAGE variable", and "Locating Message Catalog Files" in the GNU
//! gettext manual.
use crate::catalog::Catalog;
use std::{
    collections::HashSet,
    env,
    ffi::{OsStr, OsString},
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};

const DIRECTORY: &str = "/usr/share/locale";

/// The catalogs to ask, in order. Each is read when a message gets that far.
pub struct Messages {
    paths: Box<dyn Iterator<Item = PathBuf>>,
    read: Vec<Catalog>,
}

impl Messages {
    /// `domain` is the one on the command line, which comes before TEXTDOMAIN.
    pub fn new(domain: Option<&OsStr>) -> Self {
        let set = |name: &str| env::var_os(name).filter(|value| !value.is_empty());
        let domain = domain.map_or_else(|| set("TEXTDOMAIN"), |domain| Some(domain.to_owned()));
        let paths: Box<dyn Iterator<Item = PathBuf>> = match domain {
            Some(domain) if !domain.is_empty() => {
                let directory = set("TEXTDOMAINDIR").unwrap_or_else(|| DIRECTORY.into());
                let mut file = domain;
                file.push(".mo");
                let file = Path::new("LC_MESSAGES").join(file);
                let locales = locales(languages(set));
                Box::new(locales.map(move |locale| Path::new(&directory).join(locale).join(&file)))
            }
            _ => Box::new(std::iter::empty()),
        };
        Self {
            paths,
            read: Vec::new(),
        }
    }

    /// The translation of a message, if a catalog has one. A count asks for a
    /// plural form.
    pub fn translate(
        &mut self,
        context: Option<&OsStr>,
        id: &[u8],
        count: Option<u64>,
    ) -> Option<Vec<u8>> {
        // The manual's "Format of GNU MO Files" puts EOT behind a context.
        let id = match context {
            Some(context) => [context.as_bytes(), b"\x04", id].concat(),
            None => id.to_vec(),
        };
        let found = self.read.iter().find_map(|c| c.translate(&id, count));
        if found.is_some() {
            return found;
        }
        for catalog in self.paths.by_ref().filter_map(|path| Catalog::open(&path)) {
            let found = catalog.translate(&id, count);
            self.read.push(catalog);
            if found.is_some() {
                return found;
            }
        }
        None
    }
}

/// The languages to try. LANGUAGE is a list, and counts only if the locale is
/// not C.
fn languages(set: impl Fn(&str) -> Option<OsString>) -> Vec<Vec<u8>> {
    let locale = ["LC_ALL", "LC_MESSAGES", "LANG"].into_iter().find_map(&set);
    let locale = locale.map(OsString::into_vec).unwrap_or_default();
    let language = locale.split(|&b| b == b'.').next().unwrap_or_default();
    if matches!(language, b"" | b"C" | b"POSIX") {
        return Vec::new();
    }
    let Some(list) = set("LANGUAGE") else {
        return vec![locale];
    };
    let list = list.as_bytes().split(|&b| b == b':');
    list.take_while(|name| !matches!(*name, b"C" | b"POSIX"))
        .map(<[u8]>::to_vec)
        .collect()
}

/// The directories for each language, from the most specific to the least. The
/// manual has the form LL_CC.ENCODING@VARIANT, and the order is the reference's.
fn locales(languages: Vec<Vec<u8>>) -> impl Iterator<Item = OsString> {
    let mut seen = HashSet::new();
    languages
        .into_iter()
        // A name is one directory, not a path.
        .filter(|name| !name.contains(&b'/'))
        .flat_map(|name| variants(&name))
        .filter(move |name| !name.is_empty() && seen.insert(name.clone()))
        .map(OsString::from_vec)
}

fn variants(name: &[u8]) -> Vec<Vec<u8>> {
    // Each part keeps its mark. A mark without a text is left out.
    let part = |text: &[u8], mark: u8| {
        let at = text.iter().position(|&b| b == mark).unwrap_or(text.len());
        let (before, after) = text.split_at(at);
        let after = if after.len() > 1 { after } else { b"" };
        (before.to_vec(), after.to_vec())
    };
    let (name, modifier) = part(name, b'@');
    let (name, encoding) = part(&name, b'.');
    let (language, country) = part(&name, b'_');
    let plain: Vec<u8> = encoding
        .iter()
        .filter(|b| b.is_ascii_alphanumeric())
        .map(u8::to_ascii_lowercase)
        .collect();
    let prefix: &[u8] = match plain.iter().all(u8::is_ascii_digit) {
        _ if plain.is_empty() => b"",
        true => b".iso",
        false => b".",
    };
    let plain = [prefix, &plain].concat();
    let mut names = Vec::new();
    for modifier in [&modifier[..], b""] {
        for country in [&country[..], b""] {
            for encoding in [&encoding[..], &plain, b""] {
                names.push([&language, country, encoding, modifier].concat());
            }
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variables_in_order() {
        for (environment, expected) in [
            (&[][..], &[][..]),
            (&[("LANGUAGE", "fr")], &[]),
            (&[("LANG", "fr")], &["fr"]),
            (&[("LANG", "fr"), ("LC_MESSAGES", "de")], &["de"]),
            (&[("LC_MESSAGES", "fr"), ("LC_ALL", "de")], &["de"]),
            (&[("LANG", "fr"), ("LANGUAGE", "sv:de")], &["sv", "de"]),
            (&[("LANG", "fr"), ("LANGUAGE", "sv:C:de")], &["sv"]),
            (&[("LC_ALL", "C"), ("LANG", "fr"), ("LANGUAGE", "fr")], &[]),
            (&[("LC_ALL", "C.UTF-8"), ("LANGUAGE", "fr")], &[]),
            (&[("LC_ALL", "POSIX"), ("LANGUAGE", "fr")], &[]),
        ] {
            let set = |name: &str| {
                let found = environment.iter().find(|(key, _)| *key == name);
                found.map(|(_, value)| OsString::from(value))
            };
            let names = languages(set);
            let expected: Vec<_> = expected.iter().map(|e| e.as_bytes().to_vec()).collect();
            assert_eq!(names, expected, "{environment:?}");
        }
    }

    /// The expected lists were observed with the reference.
    #[test]
    fn directories_in_order() {
        for (name, expected) in [
            ("fr", "fr"),
            (
                "fr_FR.UTF-8",
                "fr_FR.UTF-8 fr_FR.utf8 fr_FR fr.UTF-8 fr.utf8 fr",
            ),
            ("fr_FR@euro", "fr_FR@euro fr@euro fr_FR fr"),
            ("fr.8859-1", "fr.8859-1 fr.iso88591 fr"),
            ("fr_.@", "fr"),
            ("../fr", ""),
        ] {
            let names = locales(vec![name.into()]).map(|name| name.into_string().unwrap());
            assert_eq!(names.collect::<Vec<_>>().join(" "), expected, "{name}");
        }
    }
}
