//! A tree-walking awk interpreter. Scalars retain their provenance because
//! comparison of a numeric input field differs from a quoted literal.
mod builtins;
mod cli;
mod eval;
mod input;
mod parser;
mod stack;
mod streams;
use parser::{Expr, Pattern, Program, Stmt};
use stack::Evaluator;
use std::{
    cell::RefCell,
    cmp::Ordering,
    collections::{BTreeMap, HashMap},
    process::ExitCode,
    rc::Rc,
};
use Value::*;

type Array = Rc<RefCell<BTreeMap<String, Value>>>;
#[derive(Clone, Debug, Default)]
enum Value {
    #[default]
    Unset,
    Num(f64),
    Str(String),
    Input(String),
    Big(String),
    Arr(Array),
}

fn prefix(s: &str) -> f64 {
    let s = s.trim_start();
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
            Str(s) | Input(s) | Big(s) => prefix(s),
            _ => 0.,
        }
    }
    fn text(&self) -> String {
        match self {
            // Shortest round-trip decimal can change the low integer digits.
            Num(n) if n.abs() >= (1u64 << 53) as f64 => format!("{n:.0}"),
            Num(n) => n.to_string(),
            Str(s) | Input(s) | Big(s) => s.clone(),
            _ => String::new(),
        }
    }
    fn numeric(&self) -> bool {
        match self {
            Input(s) => {
                let s = s.trim();
                s.contains(|c: char| c.is_ascii_digit()) && s.parse::<f64>().is_ok()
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
                    self.text().parse::<bu_num::Number>(),
                    b.text().parse::<bu_num::Number>(),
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
    Item(Array, String),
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
    pending_ofs: Option<String>,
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
            .map(|(i, s)| (i.to_string(), Input(s.clone())))
            .collect();
        let env = std::env::vars_os()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    Input(v.to_string_lossy().into_owned()),
                )
            })
            .collect();
        let mut info = BTreeMap::from([
            ("FS".into(), Str("FS".into())),
            ("pid".into(), Num(std::process::id() as f64)),
            ("version".into(), Str(env!("CARGO_PKG_VERSION").into())),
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
            return a.borrow().get(k).cloned().unwrap_or_default();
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
    fn regex(&self, s: &str) -> Res<bu_regex::Regex> {
        let options = bu_regex::Options {
            icase: self.get("IGNORECASE").truth() && !self.cfg.traditional,
            ..Default::default()
        };
        bu_regex::Regex::new(&parser::regex_pattern(s), options)
            .map_err(|e| format!("invalid regexp: {e}").into())
    }
    fn record(&mut self, s: String) -> Res<()> {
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
    fn input_value(&self, s: String) -> Value {
        if self.cfg.non_decimal {
            let t = s.trim();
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
    fn string(&self, v: &Value, fmt: &str) -> Res<String> {
        match v {
            Big(s) if s.contains('.') => {
                self.format_with(&self.get(fmt).text(), std::slice::from_ref(v), |x| {
                    Ok(x.text())
                })
            }
            Num(n) if n.fract() != 0. => {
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
    async fn key(&mut self, args: &[Expr]) -> Res<String> {
        let mut parts = vec![];
        for arg in args {
            let v = self.eval(arg).await?;
            parts.push(self.string(&v, "CONVFMT")?)
        }
        Ok(parts.join(&self.get("SUBSEP").text()))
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
                .join(ofs);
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
    fn as_string(&self, v: &Value) -> Res<String> {
        self.string(v, "CONVFMT")
    }
}
impl Evaluator<'_> {
    async fn eval_string(&mut self, e: &Expr) -> Res<String> {
        let v = self.eval(e).await?;
        self.as_string(&v)
    }
    async fn pattern(&mut self, e: &Expr) -> Res<String> {
        if let Expr::Regex(s) = e {
            Ok(s.clone())
        } else {
            self.eval_string(e).await
        }
    }
}
pub fn run() -> ExitCode {
    if let Err(e) = bu_sys::default_sigpipe() {
        eprintln!("{e}");
        return 2.into();
    }
    let cfg = match cli::parse() {
        Ok(Some(c)) => c,
        Ok(None) => return ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            return 2.into();
        }
    };
    let name = cfg.args[0].clone();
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
