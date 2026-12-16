use super::*;

fn assignment(op: &str) -> bool {
    matches!(op, "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "^=")
}

impl Evaluator<'_> {
    fn arithmetic(&self, op: &str, a: &Value, b: &Value) -> Res<Value> {
        let number = |v: &Value| {
            if self.cfg.posix {
                if let Str(s) | Input(s) = v {
                    let s = s.trim_ascii();
                    if let Some(digits) = s.strip_prefix(b"0x").or_else(|| s.strip_prefix(b"0X")) {
                        return digits
                            .iter()
                            .map_while(|&c| char::from(c).to_digit(16))
                            .fold(0., |n, d| n * 16. + f64::from(d));
                    }
                }
            }
            v.num()
        };
        let (x, y) = (number(a), number(b));
        if self.cfg.big {
            let decimal = |v: &Value| {
                syntax(&v.text())
                    .trim_ascii()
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
    async fn matches(&mut self, s: &[u8], re: &Expr) -> Res<bool> {
        stack::boxed(self.stack, async move {
            let pat = self.pattern(re).await?;
            Ok(self
                .regex(&pat)?
                .is_match_bytes(&Subject::new(s, self.cfg.bytes).text)
                .map_err(|e| e.to_string())?)
        })
        .await
    }
    pub(super) async fn eval(&mut self, e: &Expr) -> Res<Value> {
        stack::boxed(self.stack, async move {
            match e {
                Expr::Num(s) if self.cfg.big && !s.contains(['e', 'E']) => Ok(Big(s.clone())),
                Expr::Num(s) => Ok(Num(s.parse().map_err(|_| "invalid number")?)),
                Expr::Str(s) => Ok(Str(s.clone())),
                Expr::Regex(_) => {
                    let record = self.whole_record()?;
                    Ok(self.matches(&record.text(), e).await?.into())
                }
                Expr::Var(_) | Expr::Field(_) | Expr::Index(..) => {
                    let p = self.place(e).await?;
                    let v = self.read(&p)?;
                    if let (Place::Var(k), Unset) = (&p, &v) {
                        let lint = self.get("LINT");
                        if lint.truth() {
                            let msg = format!("reference to uninitialized variable \x60{k}'");
                            if lint.text() == b"fatal" {
                                return Err(msg.into());
                            }
                            eprintln!(
                                "{}: cmd. line:{}: warning: {msg}",
                                self.cfg.args[0].diagnostic(),
                                self.line
                            );
                        }
                    }
                    Ok(v)
                }
                Expr::Call(name, args) => self.call(name, args).await,
                Expr::Unary(op, a) => match op.as_str() {
                    "!" => Ok((!self.eval(a).await?.truth()).into()),
                    "+" | "-" => {
                        let v = self.eval(a).await?;
                        self.arithmetic(op, &Num(0.), &v)
                    }
                    _ => {
                        let p = self.place(a).await?;
                        let old = self.read(&p)?;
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
                Expr::Binary(op, a, b) => self.binary(op, a, b).await,
                Expr::Ternary(cond, a, b) => {
                    if self.eval(cond).await?.truth() {
                        self.eval(a).await
                    } else {
                        self.eval(b).await
                    }
                }
                Expr::Tuple(args) => Ok(Str(self.key(args).await?)),
                Expr::Getline(target, src) => self.getline(target.as_deref(), src.as_ref()).await,
            }
        })
        .await
    }
    async fn binary(&mut self, op: &str, a: &Expr, b: &Expr) -> Res<Value> {
        stack::boxed(self.stack, async move {
            if assignment(op) {
                let p = self.place(a).await?;
                let mut rhs = self.eval(b).await?;
                if op != "=" {
                    let old = self.read(&p)?;
                    rhs = self.arithmetic(&op[..1], &old, &rhs)?
                }
                if matches!(rhs, Arr(_))
                    || (!matches!(p, Place::Field(_)) && matches!(self.read(&p)?, Arr(_)))
                {
                    return Err("array used in scalar assignment".into());
                }
                self.store(p, rhs.clone())?;
                return Ok(rhs);
            }
            // A delimiter conditional can inspect a growing string on every
            // record. Testing emptiness needs neither a clone nor case folding.
            if matches!(op, "==" | "!=") {
                if let (Expr::Var(k), Expr::Str(s)) | (Expr::Str(s), Expr::Var(k)) = (a, b) {
                    if s.is_empty() {
                        if let Some(Str(value)) = self.lookup(k) {
                            return Ok((value.is_empty() == (op == "==")).into());
                        }
                    }
                }
            }
            let l = self.eval(a).await?;
            match op {
                "in" => {
                    return Ok(self
                        .array(b)
                        .await?
                        .borrow()
                        .contains_key(&self.string(&l, "CONVFMT")?)
                        .into())
                }
                "&&" => return Ok((l.truth() && self.eval(b).await?.truth()).into()),
                "||" => return Ok((l.truth() || self.eval(b).await?.truth()).into()),
                "~" | "!~" => {
                    return Ok((self.matches(&self.string(&l, "CONVFMT")?, b).await?
                        == (op == "~"))
                        .into())
                }
                _ => (),
            }
            let r = self.eval(b).await?;
            match op {
                " " => Ok(Str([self.as_string(&l)?, self.as_string(&r)?].concat())),
                "==" | "!=" | "<" | ">" | "<=" | ">=" => {
                    let cmp = if l.numeric() && r.numeric() {
                        l.cmp_value(&r)
                    } else {
                        let (a, b) = (self.as_string(&l)?, self.as_string(&r)?);
                        if !self.cfg.traditional && self.get("IGNORECASE").truth() {
                            folded(&a, self.cfg.bytes).cmp(folded(&b, self.cfg.bytes))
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
        })
        .await
    }
    async fn call(&mut self, name: &str, args: &[Expr]) -> Res<Value> {
        stack::boxed(self.stack, async move {
            if self.program.functions.contains_key(name) {
                let mut values = Vec::new();
                let mut actuals = HashMap::new();
                for (i, x) in args.iter().enumerate() {
                    if matches!(x, Expr::Index(..)) {
                        let p = self.place(x).await?;
                        values.push(self.read(&p)?);
                        actuals.insert(i, p);
                    } else {
                        values.push(self.eval(x).await?);
                        if let Expr::Var(k) = x {
                            actuals.insert(i, Place::Var(k.clone()));
                        }
                    }
                }
                return self.invoke(name, values, actuals).await;
            }
            if self.cfg.traditional
                && matches!(
                    name,
                    "mkbool"
                        | "dcgettext"
                        | "gensub"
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
                let path = if let Some(x) = args.first() {
                    self.eval_string(x).await?
                } else {
                    Vec::new()
                };
                let direction = if let Some(x) = args.get(1) {
                    self.eval_string(x).await?
                } else {
                    Vec::new()
                };
                let code = match name {
                    "system" => self.streams.system(&path),
                    "close" => self.streams.close(&path, &direction),
                    _ => self.streams.flush(&path),
                };
                return Ok(Num(match code {
                    Ok(n) => n as f64,
                    Err(Flow::Error(s)) => {
                        self.set("ERRNO", Str(s.into_bytes()));
                        -1.
                    }
                    Err(f) => return Err(f),
                }));
            }
            self.builtin(name, args).await
        })
        .await
    }
    pub(super) async fn invoke(
        &mut self,
        name: &str,
        values: Vec<Value>,
        mut actuals: HashMap<usize, Place>,
    ) -> Res<Value> {
        let prog = self.stack.program;
        let (params, body) = prog
            .functions
            .get(name)
            .ok_or_else(|| format!("function '{name}' not defined"))?;
        let mut frame = HashMap::new();
        let mut aliases = HashMap::new();
        let mut values = values.into_iter();
        for (i, k) in params.iter().enumerate() {
            let v = values.next().unwrap_or_default();
            if matches!(v, Unset) {
                if let Some(actual) = actuals.remove(&i) {
                    aliases.insert(k.clone(), actual);
                }
            }
            frame.insert(k.clone(), v);
        }
        drop(values);
        drop(actuals);
        self.frames.push(frame);
        self.aliases.push(aliases);
        let flow = self.suspend(body).await;
        self.frames.pop();
        self.aliases.pop();
        match flow {
            Err(Flow::Return(v)) => Ok(v),
            Ok(()) => Ok(Unset),
            Err(f) => Err(f),
        }
    }
    async fn print(
        &mut self,
        formatted: bool,
        args: &[Expr],
        redirect: Option<&(String, Expr)>,
    ) -> Res<()> {
        stack::boxed(self.stack, async move {
            let mut values = Vec::with_capacity(args.len());
            for arg in args {
                values.push(self.eval(arg).await?);
            }
            let text = if formatted {
                let (fmt, rest) = values.split_first().ok_or("printf requires a format")?;
                self.format(&self.as_string(fmt)?, rest)?
            } else {
                let mut line = if values.is_empty() {
                    self.whole_record()?.text()
                } else {
                    values
                        .iter()
                        .map(|v| self.string(v, "OFMT"))
                        .collect::<Res<Vec<_>>>()?
                        .join(self.get("OFS").text().as_slice())
                };
                line.extend(self.get("ORS").text());
                line
            };
            if let Some((op, x)) = redirect {
                if self.cfg.sandbox {
                    return Err("redirection not allowed in sandbox mode".into());
                }
                let path = self.eval_string(x).await?;
                self.streams.output(Some((op, &path)), &text)
            } else {
                self.streams.output(None, &text)
            }
        })
        .await
    }
    async fn loop_body(&mut self, body: &[Stmt]) -> Res<bool> {
        stack::boxed(self.stack, async move {
            match self.block(body).await {
                Ok(()) | Err(Flow::Continue) => Ok(true),
                Err(Flow::Break) => Ok(false),
                Err(f) => Err(f),
            }
        })
        .await
    }
    // Evaluate the suffix before taking the destination only when no
    // subexpression can overwrite it, including a user-defined function.
    fn read_only(&self, e: &Expr) -> bool {
        match e {
            Expr::Var(_) | Expr::Str(_) | Expr::Num(_) | Expr::Regex(_) => true,
            Expr::Field(i) => self.read_only(i),
            Expr::Call(name, args) => {
                matches!(
                    name.as_str(),
                    "sprintf" | "substr" | "length" | "tolower" | "toupper" | "int" | "index"
                ) && !self.program.functions.contains_key(name)
                    && args.iter().all(|arg| self.read_only(arg))
            }
            Expr::Ternary(test, yes, no) => {
                self.read_only(test) && self.read_only(yes) && self.read_only(no)
            }
            Expr::Binary(op, a, b) => {
                op != "in" && !assignment(op) && self.read_only(a) && self.read_only(b)
            }
            _ => false,
        }
    }
    // Only discard-context assignments can reuse the value without making
    // a copy for the enclosing expression.
    async fn append(&mut self, e: &Expr) -> Res<bool> {
        let Expr::Binary(op, lhs, rhs) = e else {
            return Ok(false);
        };
        let Expr::Var(name) = lhs.as_ref() else {
            return Ok(false);
        };
        if op != "=" || name == "NF" {
            return Ok(false);
        }
        let mut head = rhs.as_ref();
        let mut parts = Vec::new();
        while let Expr::Binary(op, left, right) = head {
            if op != " " || !self.read_only(right) {
                return Ok(false);
            }
            parts.push(right.as_ref());
            head = left;
        }
        if parts.is_empty() || head != lhs.as_ref() {
            return Ok(false);
        }
        if !matches!(self.lookup(name), Some(Str(_))) {
            return Ok(false);
        }
        let mut suffix = Vec::new();
        for part in parts.into_iter().rev() {
            suffix.extend(self.eval_string(part).await?);
        }
        let vm: &mut Vm = self;
        let slot = vm
            .frames
            .last_mut()
            .and_then(|f| f.get_mut(name))
            .or_else(|| vm.globals.get_mut(name));
        let Some(Str(mut value)) = slot.map(std::mem::take) else {
            unreachable!()
        };
        value.extend(suffix);
        self.set(name, Str(value));
        Ok(true)
    }
    pub(super) async fn block(&mut self, body: &[Stmt]) -> Res<()> {
        stack::boxed(self.stack, async move {
            for mut stmt in body {
                while let Stmt::Located(line, inner) = stmt {
                    self.line = *line;
                    stmt = inner;
                }
                match stmt {
                    Stmt::Located(..) => unreachable!(),
                    Stmt::Expr(e) => {
                        if !self.append(e).await? {
                            self.eval(e).await?;
                        }
                    }
                    Stmt::Print(fmt, args, r) => self.print(*fmt, args, r.as_ref()).await?,
                    Stmt::If(c, y, n) => {
                        if self.eval(c).await?.truth() {
                            self.block(y).await?
                        } else {
                            self.block(n).await?
                        }
                    }
                    Stmt::While(c, b) => {
                        while self.eval(c).await?.truth() {
                            if !self.loop_body(b).await? {
                                break;
                            }
                        }
                    }
                    Stmt::Do(b, c) => {
                        while self.loop_body(b).await? && self.eval(c).await?.truth() {}
                    }
                    Stmt::For(init, c, inc, b) => {
                        if let Some(e) = init {
                            self.eval(e).await?;
                        }
                        loop {
                            if let Some(e) = c {
                                if !self.eval(e).await?.truth() {
                                    break;
                                }
                            }
                            if !self.loop_body(b).await? {
                                break;
                            }
                            if let Some(e) = inc {
                                self.eval(e).await?;
                            }
                        }
                    }
                    Stmt::ForIn(k, e, b) => {
                        let a = self.array(e).await?;
                        let order = self.item("PROCINFO", "sorted_in").text();
                        for key in self.keys(&a, &syntax(&order)).await? {
                            self.set(k, Str(key));
                            if !self.loop_body(b).await? {
                                break;
                            }
                        }
                    }
                    Stmt::Switch(e, cases) => {
                        let v = self.eval(e).await?;
                        let mut start = None;
                        for (i, (case, _)) in cases.iter().enumerate() {
                            let hit = match case {
                                None => {
                                    start = Some(i);
                                    false
                                }
                                Some(re @ Expr::Regex(_)) => {
                                    self.matches(&self.as_string(&v)?, re).await?
                                }
                                Some(x) => {
                                    let w = self.eval(x).await?;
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
                            match self.block(b).await {
                                Err(Flow::Break) => break,
                                r => r?,
                            }
                        }
                    }
                    Stmt::Delete(e) => {
                        if let Expr::Index(a, args) = e {
                            let key = self.key(args).await?;
                            self.array(a).await?.borrow_mut().remove(&key);
                        } else {
                            self.array(e).await?.borrow_mut().clear()
                        }
                    }
                    Stmt::Break => return Err(Flow::Break),
                    Stmt::Continue => return Err(Flow::Continue),
                    Stmt::Next => return Err(Flow::Next),
                    Stmt::NextFile => return Err(Flow::NextFile),
                    Stmt::Return(e) => {
                        return Err(Flow::Return(if let Some(x) = e {
                            self.eval(x).await?
                        } else {
                            Unset
                        }))
                    }
                    Stmt::Exit(e) => {
                        if let Some(x) = e {
                            self.status = self.eval(x).await?.num() as i64 as u8
                        }
                        return Err(Flow::Exit);
                    }
                }
            }
            Ok(())
        })
        .await
    }
}
