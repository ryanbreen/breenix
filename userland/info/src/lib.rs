//! info(1): read documentation in the Info format. `manual` reads the format,
//! `library` finds manuals and nodes, and `reader` shows them on a terminal.
//! This file has the command line, and the output for a file or a pipe.
#![forbid(unsafe_code)]
mod keys;
mod library;
mod manual;
mod reader;
mod view;

use bu_opt::{Arg, Spec};
use library::{index, invocation, split, Library, Place, Source};
use manual::Manual;
use std::{
    collections::HashSet,
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Write},
    process::ExitCode,
    rc::Rc,
};

const HELP: &str = "Usage: info [OPTION]... [WORD]...
Read manuals in the Info format. The first WORD is a manual, as the menu in
the \"dir\" file names it. Each other WORD is an entry in the menu of the node
before it. Without WORD, show the menu of manuals. When standard output is not
a terminal, print the nodes and the nodes in their menus.

Choosing a manual and a node:
  -f, --file=MANUAL        read MANUAL, a name or a file, and not the menu
  -n, --node=NODE          go to NODE; more than one can be printed
  -O, --show-options, --usage  go to the node on how to run the program
      --index-search=TEXT  go to the first index entry that has TEXT
  -a, --all                use every manual with the name
  -d, --directory=DIR      look in DIR before the directories in INFOPATH
Output:
  -o, --output=FILE        write the nodes to FILE, or - for standard output
      --subnodes           with -o, also write the nodes in their menus
  -w, --where, --location  print the names of the manuals' files
  -k, --apropos=TEXT       print the entries that have TEXT in every index
Other:
      --vi-keys            use keys like those of vi and less
      --strict-node-location  accepted; pointers are always used as they are
  -h, --help               show this help
      --version            show the version
Type H in the reader for a list of its keys.";

const OPTIONS: &[Spec] = &[
    Spec::new("all", Some('a'), Arg::Flag),
    Spec::new("apropos", Some('k'), Arg::Required),
    Spec::new("directory", Some('d'), Arg::Required),
    Spec::new("file", Some('f'), Arg::Required),
    Spec::new("index-search", None, Arg::Required),
    Spec::new("node", Some('n'), Arg::Required),
    Spec::new("output", Some('o'), Arg::Required),
    Spec::new("subnodes", None, Arg::Flag),
    Spec::new("show-options", Some('O'), Arg::Flag),
    Spec::new("usage", None, Arg::Flag),
    Spec::new("where", Some('w'), Arg::Flag),
    Spec::new("location", None, Arg::Flag),
    Spec::new("vi-keys", None, Arg::Flag),
    Spec::new("strict-node-location", None, Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

fn say(message: impl std::fmt::Display) {
    let _ = writeln!(io::stderr(), "info: {message}");
}

#[derive(Default)]
struct Settings<'a> {
    all: bool,
    file: Option<&'a OsStr>,
    index: Option<String>,
    nodes: Vec<String>,
    output: Option<&'a OsStr>,
    subnodes: bool,
    usage: bool,
    paths: bool,
    vi: bool,
}

/// Where to start reading, and what went wrong on the way there.
#[derive(Default)]
struct Start {
    places: Vec<Place>,
    error: Option<String>,
    status: u8,
}

fn word(value: &OsStr) -> String {
    value.to_string_lossy().into_owned()
}

fn no_item(word: &str, at: &str) -> String {
    format!("No menu item '{word}' in node '{at}'")
}

fn no_node(name: &str) -> String {
    format!("Cannot find node '{name}'")
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<OsString> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(parsed) => parsed,
        Err(message) => {
            say(message.to_string_lossy());
            let _ = writeln!(io::stderr(), "Try 'info --help' for more information.");
            return ExitCode::FAILURE;
        }
    };
    let mut settings = Settings::default();
    let mut directories = Vec::new();
    let mut apropos = None;
    for given in &parsed.options {
        let value = given.value.unwrap_or_default();
        match given.name {
            "help" => return finish(bu_diag::stdout(|out| writeln!(out, "{HELP}")), 0),
            "version" => {
                return finish(bu_diag::print_version("info", env!("CARGO_PKG_VERSION")), 0)
            }
            "all" => settings.all = true,
            "apropos" => apropos = Some(word(value)),
            "directory" => directories.push(value),
            "file" => settings.file = Some(value),
            "index-search" => settings.index = Some(word(value)),
            "node" => settings.nodes.push(word(value)),
            "output" => settings.output = Some(value),
            "subnodes" => settings.subnodes = true,
            "show-options" | "usage" => settings.usage = true,
            "where" | "location" => settings.paths = true,
            "vi-keys" => settings.vi = true,
            _ => {}
        }
    }
    let words: Vec<String> = parsed.operands.iter().map(|w| word(w)).collect();
    let variable = std::env::var_os("INFOPATH");
    let library = Library::new(&directories, variable.as_deref());
    if let Some(text) = apropos {
        return search_indices(&library, &text);
    }
    if settings.usage && words.is_empty() && settings.file.is_none() {
        say("No program name given");
        return ExitCode::FAILURE;
    }
    if settings.paths {
        return finish(paths(&library, &settings, &words), 0);
    }

    let start = begin(&library, &settings, &words);
    if settings.output.is_none() && bu_sys::isatty_fd(1) {
        if start.places.is_empty() {
            say(start.error.as_deref().unwrap_or_default());
            return ExitCode::from(start.status);
        }
        // Several places have a menu, and not the search, to choose from.
        let index = settings.index.as_deref();
        let index = index.filter(|_| start.places.len() == 1);
        return reader::run(&library, start.places, start.error, settings.vi, index);
    }
    print(&library, &settings, start)
}

fn finish(result: io::Result<()>, status: u8) -> ExitCode {
    match result {
        Ok(()) => ExitCode::from(status),
        Err(e) => {
            say(e);
            ExitCode::FAILURE
        }
    }
}

/// Find the manual, or with --all each of them, and then the nodes in it that
/// the options and words name.
fn begin(library: &Library, settings: &Settings, words: &[String]) -> Start {
    let failed = |error: String, status: u8| Start {
        places: Vec::new(),
        error: Some(error),
        status,
    };
    let directory = Place {
        source: Source::Directory,
        point: 0,
    };
    let mut rest = words;
    let mut firsts: Vec<Place> = Vec::new();
    if let Some(file) = settings.file {
        let name = word(file);
        if name != "dir" {
            match open(library, &name) {
                Ok(place) => firsts.push(place),
                Err(reason) => return failed(format!("{name}: {reason}"), 1),
            }
        }
    } else if let Some((first, after)) = words.split_first() {
        rest = after;
        let (file, node) = split(first);
        if let (Some(_), Some(place)) = (file, library.go(first, None)) {
            firsts.push(place);
        } else if file.is_some_and(|f| library.manual(f, None).is_some()) {
            return failed(no_node(node), 0);
        } else if first.contains('/') && file.is_none() {
            match open(library, first) {
                Ok(place) => firsts.push(place),
                Err(reason) => return failed(format!("{first}: {reason}"), 1),
            }
        } else if first != "dir" {
            if settings.all {
                let manuals = library.find(first).into_iter();
                let manuals = manuals.filter_map(|path| library.load(&path).ok());
                firsts.extend(manuals.map(|m| Place::node(&m, m.top())));
            }
            if firsts.is_empty() {
                firsts.extend(choose(library, first));
            }
            if firsts.is_empty() {
                return failed(no_item(first, "(dir)Top"), 1);
            }
        }
    }
    if firsts.is_empty() {
        firsts.push(directory);
    }
    if settings.usage && settings.index.is_none() && settings.nodes.is_empty() {
        // The words go on from the node on how to run the program, so a manual
        // without one counts only when none has one.
        let has = |place: &Place| usage(place, words).is_some();
        if firsts.iter().any(has) {
            firsts.retain(has);
        }
    }
    let starts = firsts.into_iter();
    let mut starts: Vec<Start> = starts
        .map(|first| proceed(library, settings, words, rest, first))
        .collect();
    // A manual without the node matters only when no other has it.
    if starts.iter().all(|start| start.error.is_some()) {
        return starts.swap_remove(0);
    }
    starts.retain(|start| start.error.is_none());
    let mut places: Vec<Place> = Vec::new();
    for place in starts.into_iter().flat_map(|start| start.places) {
        // Two manuals can lead to one place in a third.
        if !settings.all || !places.iter().any(|p| p.same_node(&place)) {
            places.push(place);
        }
    }
    Start {
        places,
        ..Start::default()
    }
}

/// From the first place in a manual, find the nodes that the options and the
/// words after the manual's name.
fn proceed(
    library: &Library,
    settings: &Settings,
    words: &[String],
    rest: &[String],
    first: Place,
) -> Start {
    let usage = settings.usage.then(|| usage(&first, words)).flatten();
    let mut firsts = vec![usage.unwrap_or_else(|| first.clone())];
    if let (Some(text), Some(manual)) = (&settings.index, first.manual()) {
        // The reader finds it again, so that a comma goes on from there.
        let text = text.to_lowercase();
        let entries = index(manual);
        let hit = entries
            .iter()
            .find(|(r, _)| r.label.to_lowercase().contains(&text));
        match hit.and_then(|(r, _)| library.follow(r, Some(manual))) {
            Some(place) => firsts = vec![place],
            None => {
                return Start {
                    error: Some(format!("No index entries containing '{text}'")),
                    places: firsts,
                    status: 1,
                }
            }
        }
    }
    if !settings.nodes.is_empty() {
        let mut places = Vec::new();
        for name in &settings.nodes {
            match library.go(name, first.manual()) {
                Some(place) => places.push(place),
                None => {
                    return Start {
                        places: vec![first],
                        error: Some(no_node(name)),
                        status: 1,
                    }
                }
            }
        }
        firsts = places;
    }
    if !rest.is_empty() {
        let from = firsts.swap_remove(0);
        return match library.walk(from, rest) {
            Ok(place) => Start {
                places: vec![place],
                ..Start::default()
            },
            Err((place, word)) => Start {
                error: Some(no_item(&word, &place.name())),
                places: vec![place],
                status: 1,
            },
        };
    }
    Start {
        places: firsts,
        ..Start::default()
    }
}

/// The node on how to run the program that a manual is for.
fn usage(first: &Place, words: &[String]) -> Option<Place> {
    let manual = first.manual()?;
    let program = match split(words.first().map_or("", String::as_str)) {
        (Some(file), _) => file,
        (None, "") => manual.short_name(),
        (None, name) => name,
    };
    invocation(manual, program).map(|node| Place::node(manual, node))
}

/// A manual by the name of its file, as --file and a path name it.
fn open(library: &Library, name: &str) -> Result<Place, String> {
    let Some(path) = library.find(name).into_iter().next() else {
        return Err("No such file or directory".into());
    };
    let manual = library.load(&path).map_err(|e| bu_diag::file_error(&e))?;
    Ok(Place::node(&manual, manual.top()))
}

/// A manual by its entry in the menu, or by the name of its file.
fn choose(library: &Library, name: &str) -> Option<Place> {
    let directory = library.directory();
    let entries: Vec<_> = directory.menu().collect();
    let found = library::entry(entries.into_iter(), name);
    found.and_then(|r| library.follow(r, None)).or_else(|| {
        let manual = library.manual(name, None)?;
        Some(Place::node(&manual, manual.top()))
    })
}

/// --where. A manual that is not found prints nothing.
fn paths(library: &Library, settings: &Settings, words: &[String]) -> io::Result<()> {
    let name = settings.file.map(word).or_else(|| words.first().cloned());
    let found = match &name {
        None => vec!["dir".into()],
        Some(name) if settings.all => library.find(name),
        Some(_) => {
            let start = begin(library, settings, words);
            let manual = start.places.first().and_then(Place::manual);
            manual.map(|m| m.path.clone()).into_iter().collect()
        }
    };
    bu_diag::stdout(|out| {
        for path in &found {
            out.write_all(path.as_os_str().as_encoded_bytes())?;
            out.write_all(b"\n")?;
        }
        Ok(())
    })
}

/// --apropos.
fn search_indices(library: &Library, text: &str) -> ExitCode {
    let wanted = text.to_lowercase();
    let mut lines = String::new();
    for manual in library.manuals() {
        for (entry, _) in index(&manual) {
            if entry.label.to_lowercase().contains(&wanted) {
                let target = match split(&entry.target) {
                    (Some(_), _) => entry.target.clone(),
                    (None, node) => format!("({}){node}", manual.short_name()),
                };
                lines += &format!("\"{target}\" -- {}\n", entry.label);
            }
        }
    }
    if lines.is_empty() {
        say(format_args!(
            "No available info files have '{text}' in their indices"
        ));
    }
    finish(bu_diag::stdout(|out| out.write_all(lines.as_bytes())), 0)
}

/// Write the nodes, and then the nodes in the menu of each.
fn print(library: &Library, settings: &Settings, start: Start) -> ExitCode {
    let subnodes = settings.subnodes || settings.output.is_none();
    let mut text = Vec::new();
    let mut seen = HashSet::new();
    let mut status = start.status;
    for place in &start.places {
        match &place.source {
            Source::Directory => match library.first_directory() {
                Some(directory) => text.extend(directory),
                None => {
                    say("No 'dir' file with a menu of manuals was found");
                    status = 1;
                }
            },
            Source::Node(manual, node) => {
                collect(manual, *node, subnodes, &mut seen, &mut text);
            }
        }
    }
    let written = match settings.output {
        Some(name) if name != "-" => {
            let written = File::create(name).and_then(|mut file| file.write_all(&text));
            if written.is_err() {
                say(format_args!(
                    "Could not create output file '{}'",
                    name.to_string_lossy()
                ));
            }
            Ok(())
        }
        _ => bu_diag::stdout(|out| out.write_all(&text)),
    };
    if let Some(error) = start.error {
        say(error);
    }
    finish(written, status)
}

/// A node and, each once, those below it. An index's menu goes elsewhere.
fn collect(
    manual: &Rc<Manual>,
    first: usize,
    subnodes: bool,
    seen: &mut HashSet<(std::path::PathBuf, usize)>,
    text: &mut Vec<u8>,
) {
    let mut waiting = vec![first];
    while let Some(node) = waiting.pop() {
        if !seen.insert((manual.path.clone(), node)) {
            continue;
        }
        text.extend(manual.printed(node));
        let page = manual.page(node);
        if subnodes && !page.index {
            let inside = page.menu().filter(|r| split(&r.target).0.is_none());
            let mut below: Vec<usize> = inside
                .filter_map(|r| manual.locate(&r.target).map(|(node, _)| node))
                .collect();
            below.reverse();
            waiting.extend(below);
        }
    }
}
