use super::*;

impl Vm {
    fn arithmetic(&self, op: &str, a: &Value, b: &Value) -> Res<Value> {
        let (x, y) = (a.num(), b.num());
        if self.cfg.big {
            let decimal = |v: &Value| {
                v.text()
                    .trim()
                    .parse::<bu_num::Number>()
                    .or_else(|_| v.num().to_string().parse())
            };
            if let (Ok(l), Ok(r)) = (decimal(a), decimal(b)) {
                let scale = ((self.get("PREC").num().clamp(1., 100_000.)
                    * std::f64::consts::LOG10_2)
                    .ceil() as usize)
                    + 2;
                let result = match op {
                    "+" => Some(l.add(&r)),
                    "-" => Some(l.sub(&r)),
                    "*" => Some(l.mul(&r, scale)),
                    "/" if !r.is_zero() => l.div(&r, scale).ok(),
                    "%" if !r.is_zero() => l.rem(&r, 0).ok(),
                    "^" if y.fract() == 0. && y.abs() <= 100_000. => l.pow(y as i64, scale).ok(),
                    _ => None,
                };
                if let Some(n) = result {
                    let mut s = n.to_string();
                    if s.contains('.') {
                        s = s.trim_end_matches('0').trim_end_matches('.').to_owned()
                    }
                    if s.starts_with('.') {
                        s.insert(0, '0')
                    }
                    if s.starts_with("-.") {
                        s.insert(1, '0')
                    }
                    return Ok(Big(s));
                }
            }
        }
        Ok(Num(match op {
            "+" => x + y,
            "-" => x - y,
            "*" => x * y,
            "^" => x.powf(y),
            "/" | "%" if y == 0. => return Err("division by zero attempted".into()),
            "/" => x / y,
            "%" => x % y,
            _ => return Err(format!("unknown operator {op}").into()),
        }))
    }
    fn matches(&mut self, s: &str, re: &Expr) -> Res<bool> {
        let pat = self.pattern(re)?;
        Ok(self.regex(&pat)?.is_match(s).map_err(|e| e.to_string())?)
    }
    pub(super) fn eval(&mut self, e: &Expr) -> Res<Value> {
        match e {
            Expr::Num(s) if self.cfg.big && !s.contains(['e', 'E']) => Ok(Big(s.clone())),
            Expr::Num(s) => Ok(Num(s.parse().map_err(|_| "invalid number")?)),
            Expr::Str(s) => Ok(Str(s.clone())),
            Expr::Regex(_) => Ok(self.matches(&self.get("$0").text(), e)?.into()),
            Expr::Var(_) | Expr::Field(_) | Expr::Index(..) => {
                let p = self.place(e)?;
                let v = self.read(&p);
                if let (Place::Var(k), Unset) = (&p, &v) {
                    let lint = self.get("LINT");
                    if lint.truth() {
                        let msg = format!("reference to uninitialized variable \x60{k}'");
                        if lint.text() == "fatal" {
                            return Err(msg.into());
                        }
                        eprintln!(
                            "{}: cmd. line:{}: warning: {msg}",
                            self.cfg.args[0], self.line
                        );
                    }
                }
                Ok(v)
            }
            Expr::Call(name, args) => self.call(name, args),
            Expr::Unary(op, a) => match op.as_str() {
                "!" => Ok((!self.eval(a)?.truth()).into()),
                "+" | "-" => {
                    let v = self.eval(a)?;
                    self.arithmetic(op, &Num(0.), &v)
                }
                _ => {
                    let p = self.place(a)?;
                    let old = self.read(&p);
                    let new = self.arithmetic(
                        if op.ends_with("++") { "+" } else { "-" },
                        &old,
                        &Num(1.),
                    )?;
                    self.store(p, new.clone())?;
                    Ok(if op.starts_with("post") {
                        if matches!(old, Big(_)) {
                            old
                        } else {
                            Num(old.num())
                        }
                    } else {
                        new
                    })
                }
            },
            Expr::Binary(op, a, b) => self.binary(op, a, b),
            Expr::Ternary(cond, a, b) => {
                if self.eval(cond)?.truth() {
                    self.eval(a)
                } else {
                    self.eval(b)
                }
            }
            Expr::Tuple(args) => Ok(Str(self.key(args)?)),
            Expr::Getline(target, src) => self.getline(target.as_deref(), src.as_ref()),
        }
    }
    fn binary(&mut self, op: &str, a: &Expr, b: &Expr) -> Res<Value> {
        if matches!(op, "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "^=") {
            let p = self.place(a)?;
            let mut rhs = self.eval(b)?;
            if op != "=" {
                rhs = self.arithmetic(&op[..1], &self.read(&p), &rhs)?
            }
            if matches!(rhs, Arr(_)) || matches!(self.read(&p), Arr(_)) {
                return Err("array used in scalar assignment".into());
            }
            self.store(p, rhs.clone())?;
            return Ok(rhs);
        }
        let l = self.eval(a)?;
        match op {
            "in" => {
                return Ok(self
                    .array(b)?
                    .borrow()
                    .contains_key(&self.string(&l, "CONVFMT")?)
                    .into())
            }
            "&&" => return Ok((l.truth() && self.eval(b)?.truth()).into()),
            "||" => return Ok((l.truth() || self.eval(b)?.truth()).into()),
            "~" | "!~" => {
                return Ok((self.matches(&self.string(&l, "CONVFMT")?, b)? == (op == "~")).into())
            }
            _ => (),
        }
        let r = self.eval(b)?;
        match op {
            " " => Ok(Str(
                self.string(&l, "CONVFMT")? + &self.string(&r, "CONVFMT")?
            )),
            "==" | "!=" | "<" | ">" | "<=" | ">=" => {
                let cmp = if l.numeric() && r.numeric() {
                    l.cmp_value(&r)
                } else {
                    let (a, b) = (self.as_string(&l)?, self.as_string(&r)?);
                    if !self.cfg.traditional && self.get("IGNORECASE").truth() {
                        a.to_lowercase().cmp(&b.to_lowercase())
                    } else {
                        a.cmp(&b)
                    }
                };
                Ok(match op {
                    "==" => cmp.is_eq(),
                    "!=" => cmp.is_ne(),
                    "<" => cmp.is_lt(),
                    ">" => cmp.is_gt(),
                    "<=" => cmp.is_le(),
                    _ => cmp.is_ge(),
                }
                .into())
            }
            _ => self.arithmetic(op, &l, &r),
        }
    }
    fn call(&mut self, name: &str, args: &[Expr]) -> Res<Value> {
        if self.program.functions.contains_key(name) {
            let mut values = Vec::new();
            let mut actuals = HashMap::new();
            for (i, x) in args.iter().enumerate() {
                if matches!(x, Expr::Index(..)) {
                    let p = self.place(x)?;
                    values.push(self.read(&p));
                    actuals.insert(i, p);
                } else {
                    values.push(self.eval(x)?);
                    if let Expr::Var(k) = x {
                        actuals.insert(i, Place::Var(k.clone()));
                    }
                }
            }
            return self.invoke(name, values, actuals);
        }
        if self.cfg.traditional
            && matches!(
                name,
                "gensub"
                    | "patsplit"
                    | "asort"
                    | "asorti"
                    | "isarray"
                    | "typeof"
                    | "strtonum"
                    | "and"
                    | "or"
                    | "xor"
                    | "lshift"
                    | "rshift"
                    | "compl"
                    | "systime"
                    | "mktime"
                    | "strftime"
            )
        {
            return Err(format!("function \x60{name}' not defined").into());
        }
        if matches!(name, "system" | "close" | "fflush") {
            if self.cfg.sandbox && name == "system" {
                return Err("system: not allowed in sandbox mode".into());
            }
            let mut arg = |i: usize| args.get(i).map(|x| self.eval_string(x)).transpose();
            let path = arg(0)?.unwrap_or_default();
            let direction = arg(1)?.unwrap_or_default();
            let code = match name {
                "system" => self.streams.system(&path),
                "close" => self.streams.close(&path, &direction),
                _ => self.streams.flush(&path),
            };
            return Ok(Num(match code {
                Ok(n) => n as f64,
                Err(Flow::Error(s)) => {
                    self.set("ERRNO", Str(s));
                    -1.
                }
                Err(f) => return Err(f),
            }));
        }
        self.builtin(name, args)
    }
    pub(super) fn call_values(&mut self, name: &str, values: Vec<Value>) -> Res<Value> {
        self.invoke(name, values, HashMap::new())
    }
    fn invoke(
        &mut self,
        name: &str,
        values: Vec<Value>,
        mut actuals: HashMap<usize, Place>,
    ) -> Res<Value> {
        let prog = self.program.clone();
        let (params, body) = prog
            .functions
            .get(name)
            .ok_or_else(|| format!("function '{name}' not defined"))?;
        if self.frames.len() >= 256 {
            return Err("function recursion limit exceeded".into());
        }
        let mut frame = HashMap::new();
        let mut aliases = HashMap::new();
        for (i, k) in params.iter().enumerate() {
            let v = values.get(i).cloned().unwrap_or_default();
            if matches!(v, Unset) {
                if let Some(actual) = actuals.remove(&i) {
                    aliases.insert(k.clone(), actual);
                }
            }
            frame.insert(k.clone(), v);
        }
        self.frames.push(frame);
        self.aliases.push(aliases);
        let flow = self.block(body);
        self.frames.pop();
        self.aliases.pop();
        match flow {
            Err(Flow::Return(v)) => Ok(v),
            Ok(()) => Ok(Unset),
            Err(f) => Err(f),
        }
    }
    fn print(
        &mut self,
        formatted: bool,
        args: &[Expr],
        redirect: Option<&(String, Expr)>,
    ) -> Res<()> {
        let values = args.iter().map(|a| self.eval(a)).collect::<Res<Vec<_>>>()?;
        let text = if formatted {
            let (fmt, rest) = values.split_first().ok_or("printf requires a format")?;
            self.format(&self.as_string(fmt)?, rest)?
        } else {
            let line = if values.is_empty() {
                self.get("$0").text()
            } else {
                values
                    .iter()
                    .map(|v| self.string(v, "OFMT"))
                    .collect::<Res<Vec<_>>>()?
                    .join(&self.get("OFS").text())
            };
            line + &self.get("ORS").text()
        };
        if let Some((op, x)) = redirect {
            if self.cfg.sandbox {
                return Err("redirection not allowed in sandbox mode".into());
            }
            let path = self.eval_string(x)?;
            self.streams
                .output(Some((op, &path)), &text, self.cfg.bytes)
        } else {
            self.streams.output(None, &text, self.cfg.bytes)
        }
    }
    fn loop_body(&mut self, body: &[Stmt]) -> Res<bool> {
        match self.block(body) {
            Ok(()) | Err(Flow::Continue) => Ok(true),
            Err(Flow::Break) => Ok(false),
            Err(f) => Err(f),
        }
    }
    pub(super) fn block(&mut self, body: &[Stmt]) -> Res<()> {
        for stmt in body {
            match stmt {
                Stmt::Located(line, inner) => {
                    self.line = *line;
                    self.block(std::slice::from_ref(inner.as_ref()))?;
                }
                Stmt::Expr(e) => {
                    self.eval(e)?;
                }
                Stmt::Print(fmt, args, r) => self.print(*fmt, args, r.as_ref())?,
                Stmt::If(c, y, n) => {
                    if self.eval(c)?.truth() {
                        self.block(y)?
                    } else {
                        self.block(n)?
                    }
                }
                Stmt::While(c, b) => {
                    while self.eval(c)?.truth() {
                        if !self.loop_body(b)? {
                            break;
                        }
                    }
                }
                Stmt::Do(b, c) => while self.loop_body(b)? && self.eval(c)?.truth() {},
                Stmt::For(init, c, inc, b) => {
                    if let Some(e) = init {
                        self.eval(e)?;
                    }
                    loop {
                        if let Some(e) = c {
                            if !self.eval(e)?.truth() {
                                break;
                            }
                        }
                        if !self.loop_body(b)? {
                            break;
                        }
                        if let Some(e) = inc {
                            self.eval(e)?;
                        }
                    }
                }
                Stmt::ForIn(k, e, b) => {
                    let a = self.array(e)?;
                    let order = self.item("PROCINFO", "sorted_in").text();
                    for key in self.keys(&a, &order)? {
                        self.set(k, Str(key));
                        if !self.loop_body(b)? {
                            break;
                        }
                    }
                }
                Stmt::Switch(e, cases) => {
                    let v = self.eval(e)?;
                    let mut start = None;
                    for (i, (case, _)) in cases.iter().enumerate() {
                        let hit = match case {
                            None => {
                                start = Some(i);
                                false
                            }
                            Some(re @ Expr::Regex(_)) => self.matches(&self.as_string(&v)?, re)?,
                            Some(x) => {
                                let w = self.eval(x)?;
                                if v.numeric() && w.numeric() {
                                    v.cmp_value(&w).is_eq()
                                } else {
                                    self.as_string(&v)? == self.as_string(&w)?
                                }
                            }
                        };
                        if hit {
                            start = Some(i);
                            break;
                        }
                    }
                    for (_, b) in cases.iter().skip(start.unwrap_or(cases.len())) {
                        match self.block(b) {
                            Err(Flow::Break) => break,
                            r => r?,
                        }
                    }
                }
                Stmt::Delete(e) => {
                    if let Expr::Index(a, args) = e {
                        let key = self.key(args)?;
                        self.array(a)?.borrow_mut().remove(&key);
                    } else {
                        self.array(e)?.borrow_mut().clear()
                    }
                }
                Stmt::Break => return Err(Flow::Break),
                Stmt::Continue => return Err(Flow::Continue),
                Stmt::Next => return Err(Flow::Next),
                Stmt::NextFile => return Err(Flow::NextFile),
                Stmt::Return(e) => {
                    return Err(Flow::Return(
                        e.as_ref()
                            .map(|x| self.eval(x))
                            .transpose()?
                            .unwrap_or_default(),
                    ))
                }
                Stmt::Exit(e) => {
                    if let Some(x) = e {
                        self.status = self.eval(x)?.num() as i64 as u8
                    }
                    return Err(Flow::Exit);
                }
            }
        }
        Ok(())
    }
}
