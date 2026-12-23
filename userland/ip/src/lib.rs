//! ip(8) and the address, link, route, neighbour, and rule manuals.
//!
//! A command asks the kernel over rtnetlink(7). Breenix's kernel has no
//! netlink: `fallback` builds the same messages from its proc(5) tables and
//! ioctls, so one printer serves both.
#![forbid(unsafe_code)]
mod addr;
mod args;
mod fallback;
mod link;
mod names;
mod neigh;
mod out;
mod route;
mod rule;

use args::*;
use bu_netcfg::kernel::{Message, Netlink, Request, DUMP};
use bu_netcfg::{entry, refuse, Args, Net, Refusal, Result};
use names::{Names, Set};
use out::{Paint, Printer};
use std::collections::BTreeMap;
use std::io::{self, IsTerminal, Read, Write};

const HELP: &str = "Usage: ip [OPTION]... OBJECT [COMMAND [ARGUMENT]...]
       ip [-force] -batch FILE
Show or change network links, addresses, routes, neighbours, and rules.

  address show|add|change|replace|del|flush
  link    show|set|add|del|property
  route   show|get|add|change|replace|append|del|flush
  neigh   show|get|add|change|replace|del|flush
  rule    show|add|del|flush

  -4, -6, -0         use IPv4, IPv6, or link addresses only
  -f FAMILY          use inet, inet6, link, or bridge
  -s, -d             show statistics (twice for errors), or details
  -h, -iec           print statistics with units, or with powers of 1024
  -br, -o            print brief rows, or each record on one line
  -j, -p             print JSON, or JSON with indentation
  -c[=WHEN]          colour the output: always, auto, or never
  -r, -N             print host names, or numbers in place of names
  -echo              print what the kernel recorded for a change
  -l COUNT           flush in at most COUNT rounds
  -b FILE, -force    run commands from FILE, and go on after a failure
  -V                 print the version

ip(8) lists the arguments of each command.";

pub fn main(args: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    entry("ip", env!("CARGO_PKG_VERSION"), HELP, args, run)
}

#[derive(Clone, Default)]
struct Options {
    family: u8,
    stats: u8,
    details: bool,
    brief: bool,
    json: bool,
    pretty: bool,
    oneline: bool,
    color: bool,
    human: bool,
    iec: bool,
    numeric: bool,
    resolve: bool,
    echo: bool,
    force: bool,
    loops: Option<u32>,
    batch: Option<Vec<u8>>,
}
impl Options {
    /// Read the options before the object. Each may be cut short to the
    /// letters ip(8) shows outside brackets, or to any longer prefix.
    fn read(&mut self, words: &mut Words) -> Result<()> {
        while let Some(word) = words.peek().filter(|w| w.starts_with(b"-")) {
            words.next();
            let unknown = || {
                say(
                    &[b"Option \"", word, b"\" is unknown, try \"ip -help\"."],
                    255,
                )
            };
            let option = word.strip_prefix(b"--").unwrap_or(&word[1..]);
            if let Some(when) = option
                .iter()
                .position(|&b| b == b'=')
                .filter(|&i| i > 0 && b"color".starts_with(&option[..i]))
                .map(|i| &option[i + 1..])
            {
                self.color = match when {
                    b"always" => true,
                    b"never" => false,
                    b"auto" => io::stdout().is_terminal(),
                    _ => return Err(unknown()),
                };
                continue;
            }
            let is = |full: &str, least: usize| {
                option.len() >= least && full.as_bytes().starts_with(option)
            };
            match option {
                b"4" => self.family = INET,
                b"6" => self.family = INET6,
                b"0" => self.family = LINK,
                b"B" => self.family = BRIDGE,
                b"N" | b"Numeric" => self.numeric = true,
                _ if is("family", 1) => {
                    self.family = match words.value()? {
                        b"inet" => INET,
                        b"inet6" => INET6,
                        b"link" => LINK,
                        b"bridge" => BRIDGE,
                        other => return Err(wrong(other, "invalid protocol family")),
                    }
                }
                _ if is("force", 2) => self.force = true,
                _ if is("batch", 1) => self.batch = Some(words.value()?.into()),
                _ if is("brief", 2) => self.brief = true,
                _ if is("statistics", 1) => self.stats = self.stats.saturating_add(1),
                _ if is("details", 1) => self.details = true,
                _ if is("human-readable", 1) => self.human = true,
                _ if is("iec", 1) => self.iec = true,
                _ if is("json", 1) => self.json = true,
                _ if is("pretty", 1) => self.pretty = true,
                _ if is("oneline", 1) => self.oneline = true,
                _ if is("color", 1) => self.color = true,
                _ if is("resolve", 1) => self.resolve = true,
                _ if is("echo", 3) => self.echo = true,
                // Only ip monitor prints a time, and this ip has none.
                _ if is("timestamp", 1) || is("tshort", 2) => (),
                // The answer is read into a buffer that always holds it.
                _ if is("rcvbuf", 2) => {
                    let size = words.value()?;
                    if number(size).is_none() {
                        return Err(say(&[b"Invalid rcvbuf size '", size, b"'"], 255));
                    }
                }
                _ if is("loops", 1) => self.loops = Some(words.number("loops value is invalid\n")?),
                _ => return Err(unknown()),
            }
        }
        Ok(())
    }
}

/// One command in progress.
struct Ip<'a> {
    net: &'a mut Net,
    w: &'a mut dyn Write,
    opt: Options,
    out: Printer,
    names: Names,
    /// The names and flags of the links seen so far, by index.
    links: BTreeMap<u32, (Vec<u8>, u32)>,
}

fn run(net: &mut Net, argv: Args, w: &mut dyn Write) -> Result<()> {
    let mut words = Words(argv);
    let mut opt = Options::default();
    opt.read(&mut words)?;
    match opt.batch.take() {
        Some(file) => batch(net, &opt, &file, w),
        None => command(net, opt, words, w),
    }
}
fn usage() -> io::Error {
    refuse(format!("{HELP}\n"), 255)
}

fn command(net: &mut Net, opt: Options, mut words: Words, w: &mut dyn Write) -> Result<()> {
    let object = words.next().ok_or_else(usage)?;
    let is = |full: &str| !object.is_empty() && full.as_bytes().starts_with(object);
    let mut ip = Ip {
        net,
        w,
        out: Printer {
            json: opt.json,
            pretty: opt.pretty,
            oneline: opt.oneline,
            color: opt.color,
            ..Printer::default()
        },
        names: Names {
            numeric: opt.numeric,
            ..Names::default()
        },
        opt,
        links: BTreeMap::new(),
    };
    if is("help") {
        Err(usage())
    } else if is("address") {
        ip.address(words)
    } else if is("link") {
        ip.link(words)
    } else if is("route") {
        ip.route(words)
    } else if is("rule") {
        ip.rule(words)
    } else if is("neighbor") || is("neighbour") {
        ip.neighbour(words)
    } else {
        Err(say(
            &[b"Object \"", object, b"\" is unknown, try \"ip help\"."],
            1,
        ))
    }
}

/// Run the commands in a file. A malformed one ends the run. One that fails
/// does too, unless -force is given.
fn batch(net: &mut Net, opt: &Options, file: &[u8], w: &mut dyn Write) -> Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let data = if file == b"-" {
        let mut data = vec![];
        io::stdin().lock().read_to_end(&mut data)?;
        data
    } else {
        std::fs::read(std::ffi::OsStr::from_bytes(file)).map_err(|e| {
            let why = bu_netcfg::kernel::strerror(e.raw_os_error().unwrap_or(0));
            say(
                &[
                    b"Cannot open file \"",
                    file,
                    b"\" for reading: ",
                    why.as_bytes(),
                ],
                1,
            )
        })?
    };
    let mut failed = false;
    for (number, line) in batch_lines(&data) {
        let argv: Vec<&[u8]> = line.iter().map(Vec::as_slice).collect();
        let mut words = Words(&argv);
        let mut own = opt.clone();
        let result = own
            .read(&mut words)
            .and_then(|_| command(net, own, words, w));
        let Err(e) = result else { continue };
        w.flush()?;
        match e.get_ref().and_then(|x| x.downcast_ref::<Refusal>()) {
            Some(r) if r.status == 255 => return Err(e),
            Some(r) => io::stderr().lock().write_all(&r.text)?,
            None => eprintln!("ip: {e}"),
        }
        let mut err = io::stderr().lock();
        err.write_all(&[b"Command failed ", file].concat())?;
        writeln!(err, ":{number}")?;
        failed = true;
        if !opt.force {
            break;
        }
    }
    if failed {
        return Err(refuse("", 1));
    }
    Ok(())
}

/// The commands of a batch file with the numbers of their last lines: words
/// split at blanks, quotes around a word with blanks, `#` before a comment,
/// and a backslash before a line that continues.
fn batch_lines(data: &[u8]) -> Vec<(usize, Vec<Vec<u8>>)> {
    let mut list = vec![];
    let mut words: Vec<Vec<u8>> = vec![];
    for (i, line) in data.split(|&b| b == b'\n').enumerate() {
        let (line, more) = match line.strip_suffix(b"\\") {
            Some(l) => (l, true),
            None => (line, false),
        };
        let mut word: Option<Vec<u8>> = None;
        let mut quote = None;
        for &b in line {
            match (quote, b) {
                (Some(q), _) if q == b => quote = None,
                (None, b'"' | b'\'') => {
                    quote = Some(b);
                    word.get_or_insert_default();
                }
                (None, b'#') => break,
                (None, _) if b.is_ascii_whitespace() => words.extend(word.take()),
                _ => word.get_or_insert_default().push(b),
            }
        }
        words.extend(word);
        if !more && !words.is_empty() {
            list.push((i + 1, std::mem::take(&mut words)))
        }
    }
    if !words.is_empty() {
        list.push((data.split(|&b| b == b'\n').count(), words))
    }
    list
}

impl Ip<'_> {
    fn ask(&mut self, request: Request) -> Result<Vec<Message>> {
        self.net.ask(Netlink::Route, request)?.check()
    }
    /// Ask for a change, and print what the kernel recorded with -echo.
    fn change(
        &mut self,
        mut request: Request,
        show: fn(&mut Self, &Message) -> Result<()>,
    ) -> Result<()> {
        if self.opt.echo {
            request.echo();
        }
        let messages = self.ask(request)?;
        if self.opt.echo {
            for m in &messages {
                show(self, m)?
            }
            self.out.close(self.w)?
        }
        Ok(())
    }
    /// An address's colour, by its family.
    fn paint(address: &[u8]) -> Option<Paint> {
        match address.len() {
            4 => Some(Paint::Inet),
            16 => Some(Paint::Inet6),
            _ => None,
        }
    }
    /// An address in text, or its host name with -resolve.
    fn address_text(&self, bytes: &[u8]) -> Vec<u8> {
        if self.opt.resolve {
            if let Some(name) = address(bytes).and_then(|a| self.net.host_name(a)) {
                return name;
            }
        }
        match address(bytes) {
            Some(ip) => bu_inet::presentation(ip).to_string().into(),
            None => link::hexadecimal(bytes),
        }
    }
    fn name(&mut self, set: Set, n: u32) -> Result<Vec<u8>> {
        self.names.text(self.net, set, n)
    }
    /// A protocol, table, scope, group, or realm by name or number.
    fn numbered(&mut self, set: Set, word: &[u8], why: &str) -> Result<u32> {
        self.names.number(self.net, set, word, why)
    }
    /// The same for a field of one byte. A greater number is refused: cut
    /// short, it would stand for another one.
    fn byte(&mut self, set: Set, word: &[u8], why: &str) -> Result<u8> {
        u8::try_from(self.numbered(set, word, why)?).map_err(|_| wrong(word, why))
    }
    /// Delete what `list` finds until it finds nothing, as each flush does.
    fn flush(
        &mut self,
        what: &str,
        mut list: impl FnMut(&mut Self, bool) -> Result<Vec<Request>>,
    ) -> Result<()> {
        let most = self.opt.loops.unwrap_or(10);
        let mut round = 0;
        loop {
            let requests = list(self, round == 0)?;
            if requests.is_empty() {
                if self.opt.stats > 0 {
                    if round == 0 {
                        writeln!(self.w, "Nothing to flush.")?
                    } else {
                        let s = if round == 1 { "" } else { "s" };
                        writeln!(self.w, "*** Flush is complete after {round} round{s} ***")?
                    }
                }
                return Ok(());
            }
            if most != 0 && round == most {
                return Err(refuse(
                    format!("*** Flush not completed bailing out after {most} rounds\n"),
                    1,
                ));
            }
            round += 1;
            if self.opt.stats > 0 {
                writeln!(
                    self.w,
                    "\n*** Round {round}, deleting {} {what} ***",
                    requests.len()
                )?;
                self.w.flush()?
            }
            for r in requests {
                let answer = self.net.ask(Netlink::Route, r)?;
                // Deleting a primary address or a link's route deletes the
                // ones that depend on it: they are gone before their turn.
                if answer
                    .error
                    .as_ref()
                    .is_none_or(|e| matches!(e.errno, 2 | 3 | 99))
                {
                    continue;
                }
                answer.check()?;
            }
        }
    }
    /// Every message of one kind that a dump returns.
    fn dump(&mut self, kind: u16, header: &[u8]) -> Result<Vec<Message>> {
        self.ask(Request::new(kind, DUMP, header))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_files_split_into_commands() {
        let text = b"# only a comment\nlink show \"a b\" # rest\n\naddr \\\n  add ''\nrule";
        let got: Vec<(usize, Vec<String>)> = batch_lines(text)
            .into_iter()
            .map(|(n, l)| {
                (
                    n,
                    l.into_iter()
                        .map(|w| String::from_utf8(w).unwrap())
                        .collect(),
                )
            })
            .collect();
        let want = [
            (2, vec!["link", "show", "a b"]),
            (5, vec!["addr", "add", ""]),
            (6, vec!["rule"]),
        ];
        assert_eq!(
            got,
            want.map(|(n, l)| (n, l.into_iter().map(String::from).collect()))
        );
    }
}
