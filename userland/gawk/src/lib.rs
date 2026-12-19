//! A tree-walking awk interpreter. Scalars retain their provenance because
//! comparison of a numeric input field differs from a quoted literal.
#![forbid(unsafe_code)]
mod builtins;
mod cli;
mod eval;
mod input;
mod parser;
mod stack;
mod streams;
use bu_bytes::{ByteSlice, ByteString, Unit};
use parser::{Expr, Pattern, Program, Stmt};
use stack::Evaluator;
use std::ffi::OsStr;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::{
    cell::RefCell,
    cmp::Ordering,
    collections::{BTreeMap, HashMap},
    process::ExitCode,
    rc::Rc,
};
use Value::*;

// The lexer and format parser recognize ASCII syntax. Give them a
// reversible one-char-per-byte view, never used for character operations.
fn syntax(bytes: &[u8]) -> String {
    bytes.iter().copied().map(char::from).collect()
}
fn raw(s: &str) -> Vec<u8> {
    s.chars()
        .map(|c| u8::try_from(c).expect("byte syntax"))
        .collect()
}

fn case(s: &[u8], upper: bool, bytes: bool) -> Vec<u8> {
    if bytes {
        return if upper {
            s.to_ascii_uppercase()
        } else {
            s.to_ascii_lowercase()
        };
    }
    let mut out = ByteString::default();
    for unit in s.units() {
        match unit {
            Unit::Scalar(c) if upper => {
                let mut mapped = c.to_uppercase();
                let first = mapped.next().unwrap();
                out.push_unit(Unit::Scalar(if mapped.next().is_none() {
                    first
                } else {
                    c
                }));
            }
            Unit::Scalar(c) => {
                for ch in c.to_lowercase() {
                    out.push_unit(Unit::Scalar(ch));
                }
            }
            Unit::Invalid(b) => out.push(b),
        }
    }
    out.0
}

// Keep folded bytes distinct from scalars. Re-decoding the result could
// join neighboring bytes and change the character position returned by index.
fn folded(s: &[u8], bytes: bool) -> impl Iterator<Item = (char, bool)> + '_ {
    units(s, bytes).map(|u| match u {
        // String comparisons lowercase once. Regex folding also equates ς and σ.
        Unit::Scalar(c) => (c.to_lowercase().next().unwrap_or(c), false),
        Unit::Invalid(b) => (bu_regex::fold(char::from(b)), true),
    })
}

fn units(s: &[u8], bytes: bool) -> impl Iterator<Item = Unit> + '_ {
    let (raw, text) = s.split_at(if bytes { s.len() } else { 0 });
    raw.iter().copied().map(Unit::Invalid).chain(text.units())
}

// In -b mode a regex must be able to match *part* of a valid scalar.
// Only that mode needs the one-character-per-byte view. Translate match
// positions back before slicing the original record or advancing the scan.
struct Subject<'a> {
    text: std::borrow::Cow<'a, [u8]>,
    offsets: Option<Vec<usize>>,
}
impl<'a> Subject<'a> {
    fn new(s: &'a [u8], bytes: bool) -> Self {
        if !bytes || s.is_ascii() {
            return Self {
                text: s.into(),
                offsets: None,
            };
        }
        let text = syntax(s);
        let offsets = text
            .char_indices()
            .map(|(i, _)| i)
            .chain([text.len()])
            .collect();
        Self {
            text: text.into_bytes().into(),
            offsets: Some(offsets),
        }
    }
    fn start(&self, i: usize) -> usize {
        self.offsets.as_ref().map_or(i, |v| v[i])
    }
    fn original(&self, i: usize) -> usize {
        self.offsets
            .as_ref()
            .map_or(i, |v| v.partition_point(|&x| x < i))
    }
    fn span(&self, range: std::ops::Range<usize>) -> std::ops::Range<usize> {
        self.original(range.start)..self.original(range.end)
    }
    fn captures(&self, re: &bu_regex::Regex, from: usize) -> Res<Option<bu_regex::Captures>> {
        let mut result = re
            .captures_at_bytes(&self.text, self.start(from))
            .map_err(|e| e.to_string())?;
        if let Some(caps) = &mut result {
            for range in caps.iter_mut().flatten() {
                *range = self.span(range.clone());
            }
        }
        Ok(result)
    }
}

type Array = Rc<RefCell<BTreeMap<Vec<u8>, Value>>>;
#[derive(Clone, Debug, Default)]
enum Value {
    #[default]
    Unset,
    Num(f64),
    Str(Vec<u8>),
    Input(Vec<u8>),
    Big(String),
    Arr(Array),
}

fn signed_special(s: &str) -> bool {
    s.len() == 4
        && s.starts_with(['+', '-'])
        && (s[1..].eq_ignore_ascii_case("inf") || s[1..].eq_ignore_ascii_case("nan"))
}
fn prefix(s: &[u8]) -> f64 {
    let s = s.utf8_chunks().next().map_or("", |c| c.valid());
    let s = s.trim_ascii_start();
    if signed_special(s.trim_ascii_end()) {
        return s.trim_ascii_end().parse().unwrap_or(0.);
    }
    let mut i = usize::from(s.starts_with(['+', '-']));
    let b = s.as_bytes();
    while b.get(i).is_some_and(u8::is_ascii_digit) {
        i += 1
    }
    if b.get(i) == Some(&b'.') {
        i += 1;
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1
        }
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        let mut j = i + 1;
        if matches!(b.get(j), Some(b'+' | b'-')) {
            j += 1
        }
        if b.get(j).is_some_and(u8::is_ascii_digit) {
            i = j;
            while b.get(i).is_some_and(u8::is_ascii_digit) {
                i += 1
            }
        }
    }
    s[..i].parse().unwrap_or(0.)
}
impl Value {
    fn num(&self) -> f64 {
        match self {
            Num(n) => *n,
            Str(s) | Input(s) => prefix(s),
            Big(s) => prefix(s.as_bytes()),
            _ => 0.,
        }
    }
    fn text(&self) -> Vec<u8> {
        match self {
            // Shortest round-trip decimal can change the low integer digits.
            Num(n) if *n == 0. => b"0".to_vec(),
            Num(n) if n.is_nan() => b"+nan".to_vec(),
            Num(n) if n.is_infinite() => format!("{n:+}").into_bytes(),
            Num(n) if n.abs() >= (1u64 << 53) as f64 => format!("{n:.0}").into_bytes(),
            Num(n) => n.to_string().into_bytes(),
            Str(s) | Input(s) => s.clone(),
            Big(s) => s.as_bytes().to_vec(),
            _ => Vec::new(),
        }
    }
    fn numeric(&self) -> bool {
        match self {
            Input(s) => {
                let Ok(s) = std::str::from_utf8(s) else {
                    return false;
                };
                let s = s.trim_ascii();
                signed_special(s)
                    || s.contains(|c: char| c.is_ascii_digit()) && s.parse::<f64>().is_ok()
            }
            Num(_) | Big(_) | Unset => true,
            _ => false,
        }
    }
    fn truth(&self) -> bool {
        if self.numeric() {
            self.num() != 0.
        } else {
            !self.text().is_empty()
        }
    }
    fn cmp_value(&self, b: &Self) -> Ordering {
        if self.numeric() && b.numeric() {
            if matches!(self, Big(_)) || matches!(b, Big(_)) {
                if let (Ok(x), Ok(y)) = (
                    syntax(&self.text()).parse::<bu_num::Number>(),
                    syntax(&b.text()).parse::<bu_num::Number>(),
                ) {
                    return x.cmp(&y);
                }
            }
            self.num().partial_cmp(&b.num()).unwrap_or(Ordering::Equal)
        } else {
            self.text().cmp(&b.text())
        }
    }
}
impl From<bool> for Value {
    fn from(b: bool) -> Self {
        Num(u8::from(b) as f64)
    }
}

#[derive(Debug)]
enum Flow {
    Break,
    Continue,
    Next,
    NextFile,
    Return(Value),
    Exit,
    Error(String),
    Open(Vec<u8>, String),
}
impl From<String> for Flow {
    fn from(s: String) -> Self {
        Self::Error(s)
    }
}
impl From<&str> for Flow {
    fn from(s: &str) -> Self {
        s.to_owned().into()
    }
}
impl From<std::io::Error> for Flow {
    fn from(e: std::io::Error) -> Self {
        e.to_string().into()
    }
}
type Res<T> = Result<T, Flow>;

// Resolve a subscript once, including side effects such as a[i++]++.
enum Place {
    Var(String),
    Field(usize),
    Item(Array, Vec<u8>),
}

struct Vm {
    cfg: cli::Config,
    program: Rc<Program>,
    globals: HashMap<String, Value>,
    frames: Vec<HashMap<String, Value>>,
    // Aliases remain untyped until a subscript forces array use. Scalar
    // assignments to parameters are always local to the current call.
    aliases: Vec<HashMap<String, Place>>,
    fields: Vec<Value>,
    // Capture OFS at the last field write. A subsequent OFS assignment
    // must not change the pending record.
    pending_ofs: Option<Vec<u8>>,
    mode: String,
    seed: u64,
    rng: u64,
    status: u8,
    line: usize,
    streams: streams::Streams,
    input: input::InputFiles,
}
impl Vm {
    fn new(cfg: cli::Config, program: Program) -> Self {
        let mut vm = Self {
            cfg,
            program: Rc::new(program),
            globals: HashMap::new(),
            frames: vec![],
            aliases: vec![],
            fields: vec![],
            pending_ofs: None,
            mode: "FS".into(),
            seed: 1,
            rng: 1,
            status: 0,
            line: 1,
            streams: Default::default(),
            input: Default::default(),
        };
        for (k, v) in [
            ("FS", " "),
            ("OFS", " "),
            ("RS", "\n"),
            ("ORS", "\n"),
            ("SUBSEP", "\x1c"),
            ("CONVFMT", "%.6g"),
            ("OFMT", "%.6g"),
            ("FPAT", "[^[:space:]]+"),
            ("FILENAME", ""),
            ("RT", ""),
            ("$0", ""),
        ] {
            vm.globals.insert(k.into(), Str(v.into()));
        }
        for k in ["NR", "FNR", "NF", "ARGIND", "IGNORECASE", "RSTART"] {
            vm.set(k, Num(0.))
        }
        vm.set("PREC", Num(53.));
        vm.set("RLENGTH", Num(-1.));
        vm.set("ARGC", Num(vm.cfg.args.len() as f64));
        let argv = vm
            .cfg
            .args
            .iter()
            .enumerate()
            .map(|(i, s)| (i.to_string().into_bytes(), Input(s.clone())))
            .collect();
        let env = std::env::vars_os()
            .map(|(k, v)| (k.into_vec(), Input(v.into_vec())))
            .collect();
        let mut info = BTreeMap::from([
            ("FS".into(), Str("FS".into())),
            ("pid".into(), Num(std::process::id() as f64)),
            ("version".into(), Str(vm.cfg.version.into())),
        ]);
        if vm.cfg.csv {
            info.insert("CSV".into(), Num(1.));
        }
        for (k, v) in [("ARGV", argv), ("ENVIRON", env), ("PROCINFO", info)] {
            vm.set(k, Arr(Rc::new(RefCell::new(v))))
        }
        for (k, v) in vm.cfg.vars.clone() {
            vm.set(&k, Input(v))
        }
        vm
    }
    fn lookup(&self, k: &str) -> Option<&Value> {
        self.frames
            .last()
            .and_then(|f| f.get(k))
            .or_else(|| self.globals.get(k))
    }
    fn get(&self, k: &str) -> Value {
        self.lookup(k).cloned().unwrap_or_default()
    }
    fn item(&self, name: &str, k: &str) -> Value {
        if let Arr(a) = self.get(name) {
            return a.borrow().get(k.as_bytes()).cloned().unwrap_or_default();
        }
        Unset
    }
    fn set(&mut self, k: &str, v: Value) {
        if let Some(slot) = self.frames.last_mut().and_then(|f| f.get_mut(k)) {
            *slot = v;
            return;
        }
        if k == "FS" || (!self.cfg.traditional && matches!(k, "FPAT" | "FIELDWIDTHS")) {
            self.mode = k.into();
            if let Arr(a) = self.get("PROCINFO") {
                a.borrow_mut().insert("FS".into(), Str(k.into()));
            }
        }
        self.globals.insert(k.into(), v);
    }
    fn regex(&self, s: &[u8]) -> Res<bu_regex::Regex> {
        let options = bu_regex::Options {
            word_edges: if self.cfg.bytes {
                bu_regex::WordEdges::GawkBytes
            } else {
                bu_regex::WordEdges::Gawk
            },
            latin1_icase: true,
            icase: self.get("IGNORECASE").truth() && !self.cfg.traditional,
            ..Default::default()
        };
        let mut pattern = parser::regex_pattern(s, self.cfg.bytes);
        if self.cfg.bytes {
            pattern = syntax(&pattern).into_bytes();
        }
        bu_regex::Regex::new_bytes(&pattern, options)
            .map_err(|e| format!("invalid regexp: {e}").into())
    }
    fn record(&mut self, s: Vec<u8>) -> Res<()> {
        self.fields = self
            .split_fields(&s)?
            .into_iter()
            .map(|s| self.input_value(s))
            .collect();
        self.pending_ofs = None;
        self.set("$0", Input(s));
        self.set("NF", Num(self.fields.len() as f64));
        Ok(())
    }
    fn input_value(&self, s: Vec<u8>) -> Value {
        if self.cfg.non_decimal {
            let Ok(t) = std::str::from_utf8(&s) else {
                return Input(s);
            };
            let t = t.trim();
            let (base, digits) =
                if let Some(x) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
                    (16, x)
                } else if t.starts_with('0') {
                    (8, t)
                } else {
                    return Input(s);
                };
            if let Ok(n) = u64::from_str_radix(digits, base) {
                return Num(n as f64);
            }
        }
        Input(s)
    }
    fn string(&self, v: &Value, fmt: &str) -> Res<Vec<u8>> {
        match v {
            Big(s) if s.contains('.') => {
                self.format_with(&self.get(fmt).text(), std::slice::from_ref(v), |x| {
                    Ok(x.text())
                })
            }
            Num(n) if n.is_finite() && n.fract() != 0. => {
                self.format_with(&self.get(fmt).text(), std::slice::from_ref(v), |x| {
                    Ok(x.text())
                })
            }
            Arr(_) => Err("attempt to use array in a scalar context".into()),
            _ => Ok(v.text()),
        }
    }
}
impl Evaluator<'_> {
    async fn key(&mut self, args: &[Expr]) -> Res<Vec<u8>> {
        let mut parts = vec![];
        for arg in args {
            let v = self.eval(arg).await?;
            parts.push(self.string(&v, "CONVFMT")?)
        }
        Ok(parts.join(self.get("SUBSEP").text().as_slice()))
    }
    async fn place(&mut self, e: &Expr) -> Res<Place> {
        stack::boxed(self.stack, async move {
            match e {
                Expr::Var(k) => Ok(Place::Var(k.clone())),
                Expr::Field(x) => {
                    let i = self.eval(x).await?.num();
                    if !(0.0..=10_000_000.).contains(&i) {
                        return Err("invalid field index".into());
                    }
                    Ok(Place::Field(i as usize))
                }
                Expr::Index(base, args) => {
                    Ok(Place::Item(self.array(base).await?, self.key(args).await?))
                }
                _ => Err("expected assignable expression".into()),
            }
        })
        .await
    }
}
impl Vm {
    fn read(&mut self, p: &Place) -> Res<Value> {
        Ok(match p {
            Place::Var(k) => self.get(k),
            Place::Field(0) => self.whole_record()?,
            Place::Field(i) => self.fields.get(i - 1).cloned().unwrap_or_default(),
            Place::Item(a, k) => a.borrow_mut().entry(k.clone()).or_default().clone(),
        })
    }
    fn store(&mut self, p: Place, v: Value) -> Res<()> {
        match p {
            Place::Var(k) if k == "NF" => {
                let n = v.num();
                if !(0.0..=10_000_000.).contains(&n) {
                    return Err("invalid value assigned to NF".into());
                }
                self.fields.resize(n as usize, Unset)
            }
            Place::Var(k) => {
                if k == "OFS" && self.pending_ofs.is_some() {
                    self.whole_record()?;
                }
                self.set(&k, v);
                return Ok(());
            }
            Place::Field(0) => return self.record(self.string(&v, "CONVFMT")?),
            Place::Field(i) => {
                if self.fields.len() < i {
                    self.fields.resize(i, Unset)
                }
                self.fields[i - 1] = v
            }
            Place::Item(a, k) => {
                a.borrow_mut().insert(k, v);
                return Ok(());
            }
        }
        self.set("NF", Num(self.fields.len() as f64));
        self.pending_ofs = Some(self.get("OFS").text());
        Ok(())
    }
    fn whole_record(&mut self) -> Res<Value> {
        if let Some(ofs) = &self.pending_ofs {
            let text = self
                .fields
                .iter()
                .map(|v| self.string(v, "CONVFMT"))
                .collect::<Res<Vec<_>>>()?
                .join(ofs.as_slice());
            self.set("$0", Str(text));
            self.pending_ofs = None;
        }
        Ok(self.get("$0"))
    }
}
impl Evaluator<'_> {
    async fn assign(&mut self, e: &Expr, v: Value) -> Res<()> {
        let p = self.place(e).await?;
        self.store(p, v)
    }
    async fn array(&mut self, e: &Expr) -> Res<Array> {
        stack::boxed(self.stack, async move {
            let p = self.place(e).await?;
            self.array_at(p)
        })
        .await
    }
}
impl Vm {
    fn array_at(&mut self, p: Place) -> Res<Array> {
        match self.read(&p)? {
            Arr(a) => Ok(a),
            Unset => {
                let a = Array::default();
                if let Place::Var(k) = &p {
                    let mut key = k.as_str();
                    // Publish the array at first use, including through forwarded
                    // parameters. An absent local names a global in that caller.
                    for i in (0..self.frames.len()).rev() {
                        let frame = &mut self.frames[i];
                        if !frame.contains_key(key) {
                            break;
                        }
                        frame.insert(key.to_owned(), Arr(a.clone()));
                        let aliases = &self.aliases[i];
                        let Some(actual) = aliases.get(key) else {
                            return Ok(a);
                        };
                        for (param, arg) in aliases {
                            let same = match (actual, arg) {
                                (Place::Var(x), Place::Var(y)) => x == y,
                                (Place::Item(x, j), Place::Item(y, k)) => {
                                    Rc::ptr_eq(x, y) && j == k
                                }
                                _ => false,
                            };
                            if same && matches!(frame.get(param), Some(Unset)) {
                                frame.insert(param.clone(), Arr(a.clone()));
                            }
                        }
                        match actual {
                            Place::Var(name) => key = name,
                            Place::Item(parent, index) => {
                                parent.borrow_mut().insert(index.clone(), Arr(a.clone()));
                                return Ok(a);
                            }
                            Place::Field(_) => unreachable!(),
                        }
                    }
                    self.globals.insert(key.to_owned(), Arr(a.clone()));
                    return Ok(a);
                }
                self.store(p, Arr(a.clone()))?;
                Ok(a)
            }
            _ => Err("attempt to use scalar as array".into()),
        }
    }
}
impl Vm {
    fn as_string(&self, v: &Value) -> Res<Vec<u8>> {
        self.string(v, "CONVFMT")
    }
}
impl Evaluator<'_> {
    async fn eval_string(&mut self, e: &Expr) -> Res<Vec<u8>> {
        let v = self.eval(e).await?;
        self.as_string(&v)
    }
    async fn pattern(&mut self, e: &Expr) -> Res<Vec<u8>> {
        if let Expr::Regex(s) = e {
            Ok(s.clone())
        } else {
            self.eval_string(e).await
        }
    }
}
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    run_with_args(env!("CARGO_PKG_VERSION"), argv)
}

pub fn run_with_args(
    version: &'static str,
    argv: impl Iterator<Item = std::ffi::OsString>,
) -> ExitCode {
    if let Err(e) = bu_sys::default_sigpipe() {
        eprintln!("{e}");
        return 2.into();
    }
    let cfg = match cli::parse(version, argv) {
        Ok(Some(c)) => c,
        Ok(None) => return ExitCode::SUCCESS,
        Err((status, e)) => {
            use std::io::Write;
            let _ = std::io::stderr().write_all(&e);
            return status.into();
        }
    };
    let name = cfg.args[0].diagnostic().to_string();
    let mut vm = match parser::compile(&cfg) {
        Ok(p) => Vm::new(cfg, p),
        Err(e) => {
            eprintln!("{name}: {e}");
            return 1.into();
        }
    };
    let result = vm.execute();
    let finish = vm.streams.finish();
    if let Err(f) = result.and(finish) {
        let msg = match f {
            Flow::Open(path, why) => {
                use std::io::Write;
                let mut err = std::io::stderr().lock();
                let _ = err.write_all(
                    &[
                        name.as_bytes(),
                        b": fatal: cannot open file \x60",
                        &path,
                        b"' for reading: ",
                        why.as_bytes(),
                        b"\n",
                    ]
                    .concat(),
                );
                return 2.into();
            }
            Flow::Error(e) => e,
            _ => "invalid control transfer".into(),
        };
        eprintln!("{name}: cmd. line:{}: fatal: {msg}", vm.line);
        return 2.into();
    }
    if vm.cfg.dump.is_some() && vm.pending_ofs.is_some() {
        if let Err(Flow::Error(msg)) = vm.whole_record() {
            eprintln!("{name}: {msg}");
            return 2.into();
        }
    }
    if let Some(path) = &vm.cfg.dump {
        if let Err(e) = cli::dump(path, &vm.globals) {
            eprintln!("{name}: {e}");
            return 2.into();
        }
    }
    vm.status.into()
}

#[cfg(test)]
mod tests;
