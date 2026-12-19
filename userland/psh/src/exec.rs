//! Command execution, POSIX.1-2024 XCU 2.9.
use crate::{
    ast::*,
    builtins::{self, Builtin},
    input::Input,
    jobs::Job,
    options,
    parser::{Parser, SyntaxError},
    quote,
    script::Script,
    shell::{Flow, Frame, Opt, Shell, Unwind, Variable},
    traps::Session,
};
use bu_diag::{file_error, CANNOT_EXECUTE, FAILURE, NOT_FOUND, TROUBLE};
use bu_sys::shell::{self as sys, Fork};
use std::{
    ffi::{CString, OsStr},
    fs,
    io::Read,
    os::{
        fd::{AsRawFd, IntoRawFd, OwnedFd},
        unix::ffi::OsStrExt,
    },
    path::Path,
    rc::Rc,
};

/// sh(1p) gives this status when the shell cannot read its commands.
const READ_ERROR: i32 = 128;

/// Where a command name was found.
pub enum Found {
    Path(Bytes),
    /// A file exists but cannot be run.
    Denied(Bytes),
    Nothing,
}

/// What a command that is not a special built-in runs.
enum Run {
    Function(Rc<Command>),
    Builtin(&'static Builtin),
    File,
}

/// How a simple command is looked up.
#[derive(Clone, Copy, PartialEq)]
pub enum Lookup {
    All,
    /// `command` skips functions, and a special built-in is then ordinary.
    NoFunctions,
}

impl Shell {
    /// Read and run commands to the end of the input.
    pub fn run(&mut self, input: &mut Input, label: &str) -> Flow {
        let kept = self.interactive && (input.is_stdin() || input.again);
        // How much of the entry the history has.
        let mut recorded = 0;
        loop {
            if kept && input.at_line() {
                self.settle_history();
                recorded = 0;
            }
            let command = Parser::new(input, self).complete_command();
            if let Some(unwind) = self.unwind.take() {
                input.resume();
                return Err(unwind);
            }
            if let Some(error) = &input.failed {
                // What was read with the failure does not run either.
                self.line = input.line;
                self.error_about(b"read error", &file_error(error));
                self.status = READ_ERROR;
                return Err(Unwind::Abort);
            }
            if command.is_err() {
                input.discard_line();
            }
            if kept && input.entry.len() > recorded {
                if recorded > 0 {
                    self.forget_current();
                }
                recorded = input.entry.len();
                let function = matches!(&command, Ok(Some(list)) if list.defines());
                self.record(&input.entry, function);
            }
            match command {
                Ok(None) => break,
                Ok(Some(list)) => {
                    if self.skips() || list.0.is_empty() {
                        continue;
                    }
                    input.ran = true;
                    self.jobs.warned = self.jobs.warned.saturating_sub(1);
                    // The last command of `-c` can take the shell's place.
                    let tail = label == "-c" && input.ended();
                    match self.list(&list, tail) {
                        Err(Unwind::Abort) if self.interactive => {}
                        // `command` excuses an error of `eval` or `.`, but not
                        // one in the commands that they run.
                        Err(Unwind::Abort) => return Err(Unwind::Fatal),
                        result => result?,
                    }
                }
                Err(error) => {
                    self.syntax_error(error, label);
                    self.status = TROUBLE.into();
                    input.ran = true;
                    if !self.interactive {
                        return Err(Unwind::Abort);
                    }
                }
            }
        }
        if !input.ran {
            self.status = 0;
        }
        Ok(())
    }

    fn syntax_error(&mut self, error: SyntaxError, label: &str) {
        let mut prefix = self.source.clone();
        if !label.is_empty() {
            prefix.extend(format!(": {label}").as_bytes());
        }
        if !self.session {
            prefix.extend(format!(": line {}", error.line).as_bytes());
        }
        prefix.extend(b": ");
        let mut text = Vec::new();
        for message in error.reason.iter().chain([&error.message]) {
            text.extend([&prefix[..], message, b"\n"].concat());
        }
        if let Some(source) = error.source.filter(|_| !self.session) {
            text.extend([&prefix[..], b"`", &source, b"'\n"].concat());
        }
        self.error_text(&text);
    }

    /// Whether `set -n` is in effect, also for commands that were already read.
    /// An interactive shell ignores it, and so do its subshells.
    fn skips(&self) -> bool {
        self.option(Opt::NoExec) && !self.session
    }

    /// Run a list. With `tail`, the process ends after it.
    pub fn list(&mut self, list: &List, tail: bool) -> Flow {
        let last = list.0.len().wrapping_sub(1);
        for (i, item) in list.0.iter().enumerate() {
            if self.skips() {
                break;
            }
            if item.background {
                self.run_background(item)?;
            } else {
                self.and_or(&item.and_or, tail && i == last)?;
            }
        }
        Ok(())
    }

    fn and_or(&mut self, list: &AndOr, tail: bool) -> Flow {
        if list.rest.is_empty() {
            return self.pipeline(&list.first, tail);
        }
        // `set -e` watches only the last pipeline.
        self.guard(|shell| shell.pipeline(&list.first, false))?;
        for (i, (and, pipeline)) in list.rest.iter().enumerate() {
            if self.skips() {
                break;
            }
            if (self.status == 0) != *and {
                continue;
            }
            if i + 1 == list.rest.len() {
                self.pipeline(pipeline, tail)?;
            } else {
                self.guard(|shell| shell.pipeline(pipeline, false))?;
            }
        }
        Ok(())
    }

    /// Run commands whose failure is an answer.
    fn guard(&mut self, run: impl FnOnce(&mut Self) -> Flow) -> Flow {
        let outer = std::mem::replace(&mut self.guarded, true);
        let result = run(self);
        self.guarded = outer;
        result
    }

    /// Run the traps that a finished command kept waiting, and then apply
    /// `set -e` to it.
    pub fn check(&mut self) -> Flow {
        if self.traps.handles_any() {
            self.run_traps()?;
        }
        if self.status != 0 && self.option(Opt::ErrExit) && !self.guarded {
            return Err(Unwind::Exit);
        }
        Ok(())
    }

    fn pipeline(&mut self, pipeline: &Pipeline, tail: bool) -> Flow {
        if pipeline.bang {
            self.guard(|shell| shell.stages(pipeline, false))?;
            self.status = (self.status == 0).into();
            return Ok(());
        }
        self.stages(pipeline, tail)
    }

    fn stages(&mut self, pipeline: &Pipeline, tail: bool) -> Flow {
        if let [only] = &pipeline.commands[..] {
            self.text.clone_from(&pipeline.text);
            return self.command(only, tail);
        }
        let job = self.launch_pipeline(pipeline, true)?;
        self.finish_foreground(job)?;
        self.check()
    }

    fn launch_pipeline(&mut self, pipeline: &Pipeline, foreground: bool) -> Flow<Job> {
        let commands = &pipeline.commands;
        self.line = commands[0].line;
        let text = pipeline.text.clone();
        self.launch(commands.len(), text, foreground, &|shell, i| {
            shell.command(&commands[i], true)
        })
    }

    /// Start processes that are joined by pipes.
    pub fn start_stages(
        &mut self,
        job: &mut Job,
        count: usize,
        foreground: bool,
        run: &dyn Fn(&mut Shell, usize) -> Flow,
    ) -> Flow {
        let detached = !foreground && !self.control;
        let mut input: Option<OwnedFd> = None;
        for i in 0..count {
            let (reader, writer) = if i + 1 == count {
                (None, None)
            } else {
                let (reader, writer) = self.pipe()?;
                (Some(reader), Some(writer))
            };
            match self.spawn(Some((job, foreground)))? {
                Fork::Child => {
                    drop(reader);
                    if i == 0 && detached {
                        read_nothing();
                    }
                    for (end, fd) in [(input, 0), (writer, 1)] {
                        if let Some(end) = end {
                            // The pipe's own number closes on exec or here.
                            let _ = sys::replace(end.as_raw_fd(), fd);
                        }
                    }
                    self.finish_child(|shell| run(shell, i));
                }
                Fork::Parent(pid) => job.join(pid),
            }
            input = reader;
        }
        Ok(())
    }

    /// A pipe whose ends stay clear of the standard descriptors.
    fn pipe(&mut self) -> Flow<(OwnedFd, OwnedFd)> {
        let result = std::io::pipe().and_then(|(reader, writer)| {
            let mut ends = [OwnedFd::from(reader), OwnedFd::from(writer)];
            // Keep each low end until both have moved, or it would be reused.
            let mut low = Vec::new();
            for end in &mut ends {
                while end.as_raw_fd() <= 2 {
                    let next = end.try_clone()?;
                    low.push(std::mem::replace(end, next));
                }
            }
            Ok(ends)
        });
        match result {
            Ok([reader, writer]) => Ok((reader, writer)),
            Err(error) => {
                self.error_about(b"cannot make pipe", &file_error(&error));
                self.status = FAILURE.into();
                Err(Unwind::Abort)
            }
        }
    }

    /// Run a child's part and leave the process.
    pub fn finish_child(&mut self, run: impl FnOnce(&mut Self) -> Flow) -> ! {
        // A `break` or `return` ends at the edge of the child.
        let _ = run(self);
        self.run_exit_trap();
        std::process::exit(self.status & 0xff)
    }

    /// Whether the shell has something to do after its last command, so that
    /// the command cannot take its place.
    fn stays(&self) -> bool {
        self.control || self.traps.any()
    }

    fn run_background(&mut self, item: &Item) -> Flow {
        self.poll_jobs();
        let and_or = &item.and_or;
        let job = if and_or.rest.is_empty() && !and_or.first.bang {
            self.launch_pipeline(&and_or.first, false)?
        } else {
            self.launch(1, item.text.clone(), false, &|shell, _| {
                shell.and_or(and_or, true)
            })?
        };
        self.finish_background(job);
        Ok(())
    }

    /// Run a command substitution and return its output.
    pub fn substitute(&mut self, list: &Rc<List>) -> Flow<Bytes> {
        if list.0.is_empty() {
            self.substituted = Some(0);
            return Ok(Vec::new());
        }
        let (reader, writer) = self.pipe()?;
        let pid = match self.spawn(None)? {
            Fork::Child => {
                drop(reader);
                self.substitutions += 1;
                let _ = sys::replace(writer.as_raw_fd(), 1);
                drop(writer);
                self.finish_child(|shell| shell.list(list, true));
            }
            Fork::Parent(pid) => pid,
        };
        drop(writer);
        let mut text = Vec::new();
        // This fails if the text does not fit in memory, too.
        let result = fs::File::from(reader).read_to_end(&mut text);
        // `$?` keeps the status of the last command of this shell.
        self.substituted = Some(self.wait_child(pid)?);
        if self.interactive && self.traps.interrupting().is_some() {
            self.run_traps()?;
        }
        if let Err(error) = result {
            self.error_about(b"command substitution", &file_error(&error));
            return Err(self.abort());
        }
        while text.last() == Some(&b'\n') {
            text.pop();
        }
        text.retain(|&b| b != 0);
        Ok(text)
    }

    pub fn command(&mut self, command: &Command, tail: bool) -> Flow {
        self.line = command.line;
        if let Kind::Simple(simple) = &command.kind {
            self.simple(simple, &command.redirects, tail)?;
            return self.check();
        }
        if command.redirects.is_empty() {
            return self.compound(&command.kind, tail);
        }
        let scope = self.saved.len();
        let result = match self.redirect(&command.redirects) {
            Ok(true) => self.compound(&command.kind, false),
            Ok(false) => {
                self.status = FAILURE.into();
                self.check()
            }
            Err(error) => Err(error),
        };
        self.restore(scope);
        result
    }

    fn compound(&mut self, kind: &Kind, tail: bool) -> Flow {
        match kind {
            Kind::Simple(_) => unreachable!("the caller ran it"),
            Kind::Brace(list) => self.list(list, tail),
            Kind::Subshell(list) => {
                if tail && !self.stays() {
                    self.traps.nest();
                    self.jobs.inherited = true;
                    self.loops = 0;
                    return self.list(list, true).or(Err(Unwind::Exit));
                }
                let text = self.text.clone();
                let job = self.launch(1, text, true, &|shell, _| shell.list(list, true))?;
                self.finish_foreground(job)?;
                self.check()
            }
            Kind::For { name, words, body } => {
                let line = self.line;
                let mut values = Vec::new();
                match words {
                    Some(words) => {
                        for word in words {
                            self.expand_fields(word, &mut values)?;
                        }
                    }
                    None => values.clone_from(&self.parameters),
                }
                if !self.check_name("", name) {
                    self.status = TROUBLE.into();
                    return Err(Unwind::Abort);
                }
                if values.is_empty() {
                    self.status = 0;
                }
                let header = self.option(Opt::XTrace).then(|| {
                    let mut text = [b"for ", &name[..], b" in"].concat();
                    for value in &values {
                        text.push(b' ');
                        text.extend(quote::word(value));
                    }
                    text
                });
                self.looped(|shell| {
                    for value in values {
                        shell.line = line;
                        if let Some(header) = &header {
                            shell.trace(header)?;
                        }
                        shell.assign(name, value)?;
                        if shell.iteration(body)? {
                            break;
                        }
                    }
                    Ok(())
                })
            }
            Kind::Loop {
                until,
                condition,
                body,
            } => self.looped(|shell| {
                let mut status = 0;
                loop {
                    let ended = match shell.guard(|shell| shell.list(condition, false)) {
                        // `continue` goes back to the condition.
                        Err(Unwind::Continue(1)) => continue,
                        result => shell.iteration_of(|_| result)?,
                    };
                    if ended || (shell.status == 0) == *until {
                        if !ended {
                            shell.status = status;
                        }
                        return Ok(());
                    }
                    if shell.iteration(body)? {
                        return Ok(());
                    }
                    status = shell.status;
                }
            }),
            Kind::If { arms, otherwise } => {
                for (condition, body) in arms {
                    self.guard(|shell| shell.list(condition, false))?;
                    if self.status == 0 {
                        return self.list(body, tail);
                    }
                }
                if let Some(list) = otherwise {
                    return self.list(list, tail);
                }
                self.status = 0;
                Ok(())
            }
            Kind::Case { word, arms } => {
                let text = self.expand_text(word)?;
                if self.option(Opt::XTrace) {
                    self.trace(&[b"case ", &quote::word(&text)[..], b" in"].concat())?;
                }
                let mut matched = false;
                for arm in arms {
                    for pattern in &arm.patterns {
                        matched = matched || self.expand_pattern(pattern)?.matches(&text);
                    }
                    if matched {
                        if arm.body.0.is_empty() {
                            self.status = 0;
                        }
                        self.list(&arm.body, false)?;
                        if !arm.fall_through {
                            break;
                        }
                    }
                }
                if !matched {
                    self.status = 0;
                }
                Ok(())
            }
            Kind::Test(condition) => {
                self.status = self.condition(condition)?;
                self.check()
            }
            Kind::Function { name, body } => {
                let special = builtins::find(name).is_some_and(|b| b.special);
                if special {
                    self.error(&[b"`", &name[..], b"': is a special builtin"].concat());
                }
                if special || !self.check_name("", name) {
                    self.status = TROUBLE.into();
                    return Err(Unwind::Abort);
                }
                self.functions.insert(name.clone(), body.clone());
                self.status = 0;
                Ok(())
            }
        }
    }

    fn looped(&mut self, run: impl FnOnce(&mut Self) -> Flow) -> Flow {
        self.loops += 1;
        let result = run(self);
        self.loops -= 1;
        result
    }

    fn iteration(&mut self, body: &List) -> Flow<bool> {
        self.iteration_of(|shell| shell.list(body, false))
    }

    /// Run part of a loop and report whether the loop ends.
    fn iteration_of(&mut self, run: impl FnOnce(&mut Self) -> Flow) -> Flow<bool> {
        match run(self) {
            // No later command could end the loop.
            Ok(()) | Err(Unwind::Continue(1)) => Ok(self.skips()),
            Err(Unwind::Break(1)) => Ok(true),
            Err(Unwind::Continue(n)) => Err(Unwind::Continue(n - 1)),
            Err(Unwind::Break(n)) => Err(Unwind::Break(n - 1)),
            Err(other) => Err(other),
        }
    }

    fn simple(&mut self, simple: &Simple, redirects: &[Redirect], tail: bool) -> Flow {
        self.substituted = None;
        let mut words = Vec::new();
        for argument in &simple.words {
            if argument.assignment {
                words.push(self.expand_text(&argument.word)?);
            } else {
                self.expand_fields(&argument.word, &mut words)?;
            }
        }
        let scope = self.saved.len();
        if words.is_empty() {
            self.assign_all(&simple.assignments)?;
            // These redirections belong to a subshell environment, so what
            // their expansions assign does not last.
            let plain = redirects.iter().all(Redirect::is_plain);
            let outer = (!plain).then(|| (self.variables.clone(), self.getopts.clone()));
            let result = self.redirect(redirects);
            self.restore(scope);
            if let Some(outer) = outer {
                (self.variables, self.getopts) = outer;
            }
            if !result? {
                self.substituted = Some(FAILURE.into());
            }
            self.status = self.substituted.unwrap_or(0);
            return Ok(());
        }
        let result = self.run_words(words, &simple.assignments, redirects, Lookup::All, tail);
        self.restore(scope);
        result
    }

    fn assign_all(&mut self, assignments: &[Assignment]) -> Flow {
        for assignment in assignments {
            let value = self.expand_text(&assignment.value)?;
            if self.option(Opt::XTrace) {
                self.trace(&[&assignment.name[..], b"=", &quote::word(&value)].concat())?;
            }
            self.assign(&assignment.name, value)?;
        }
        Ok(())
    }

    /// Run an expanded command. The caller restores its redirections.
    pub fn run_words(
        &mut self,
        words: Vec<Bytes>,
        assignments: &[Assignment],
        redirects: &[Redirect],
        lookup: Lookup,
        tail: bool,
    ) -> Flow {
        let scope = self.saved.len();
        let builtin = builtins::find(&words[0]);
        let special = builtin.is_some_and(|b| b.special) && lookup == Lookup::All;
        let function = self
            .functions
            .get(&words[0])
            .filter(|_| lookup == Lookup::All && !special)
            .cloned();
        let run = match function {
            Some(body) => Run::Function(body),
            None => builtin.map_or(Run::File, Run::Builtin),
        };
        if assignments.is_empty() {
            self.trace_command(&words)?;
        }
        // The keyboard can interrupt a child that waits to open a FIFO, but
        // not an interactive shell.
        let in_child = self.interactive
            && matches!(run, Run::File)
            && assignments.is_empty()
            && redirects.iter().all(Redirect::is_plain);
        let (own, later) = redirects.split_at(if in_child { 0 } else { redirects.len() });
        // The redirections come first. They do not see the assignments, whose
        // expansions do not run if a redirection fails.
        if !self.redirect(own)? {
            self.status = FAILURE.into();
            return if special { Err(Unwind::Abort) } else { Ok(()) };
        }
        let own = self.temporary.len();
        for assignment in assignments.iter().filter(|_| !special) {
            let name = assignment.name.clone();
            let variable = self.variables.get(&name).cloned();
            self.temporary.push(Some((name, variable)));
        }
        let result = self.run_with(&words, assignments, scope, run, later, tail);
        // For `command exec` the redirections belong to `command`.
        if lookup == Lookup::All && std::mem::take(&mut self.keeps_redirects) {
            self.keep(scope);
        }
        for (name, variable) in self.temporary.split_off(own).into_iter().rev().flatten() {
            self.put_back(name, variable);
        }
        result
    }

    /// Run a command after its redirections from `scope` on. `later` holds
    /// those that its own process makes.
    fn run_with(
        &mut self,
        words: &[Bytes],
        assignments: &[Assignment],
        scope: usize,
        run: Run,
        later: &[Redirect],
        tail: bool,
    ) -> Flow {
        if !assignments.is_empty() {
            let outer = self.trace_scope.replace(scope);
            let result = self
                .assign_all(assignments)
                .and_then(|()| self.trace_command(words));
            self.trace_scope = outer;
            result?;
        }
        for assignment in assignments {
            self.variable(&assignment.name).export = true;
        }
        match run {
            Run::Function(body) => {
                let given = assignments.iter().map(|a| a.name.clone()).collect();
                self.call(&body, words.to_vec(), given)
            }
            Run::Builtin(builtin) => {
                self.status = (builtin.run)(self, words)?;
                Ok(())
            }
            Run::File => {
                let found = self.look_up(&words[0]);
                self.external(words, later, found, tail)
            }
        }
    }

    fn put_back(&mut self, name: Bytes, variable: Option<Variable>) {
        if name == b"PATH" {
            self.hashed.clear();
        }
        match variable {
            Some(variable) => drop(self.variables.insert(name, variable)),
            None => drop(self.variables.remove(&name)),
        }
    }

    fn trace_command(&mut self, words: &[Bytes]) -> Flow {
        if self.option(Opt::XTrace) {
            self.trace_words(words)?;
        }
        Ok(())
    }

    fn call(&mut self, body: &Command, mut words: Vec<Bytes>, given: Vec<Bytes>) -> Flow {
        use crate::input::Host;
        if self.deep() {
            self.error_about(&words[0], "functions are nested too deeply");
            return Err(self.abort());
        }
        words.remove(0);
        let parameters = std::mem::replace(&mut self.parameters, words);
        let loops = std::mem::take(&mut self.loops);
        self.returns += 1;
        self.frames.push(Frame {
            given,
            temporary: self.temporary.len(),
            ..Frame::default()
        });
        let result = self.command(body, false);
        let frame = self.frames.pop().unwrap_or_default();
        for (name, variable) in frame.outer.into_iter().rev() {
            self.put_back(name, variable);
        }
        if let Some(getopts) = frame.getopts {
            self.getopts = getopts;
        }
        if let Some(options) = frame.options {
            options::restore(self, options);
        }
        self.returns -= 1;
        self.loops = loops;
        self.parameters = parameters;
        match result {
            Err(Unwind::Return) => Ok(()),
            result => result,
        }
    }

    pub fn external(
        &mut self,
        words: &[Bytes],
        redirects: &[Redirect],
        found: Found,
        tail: bool,
    ) -> Flow {
        if !tail || self.stays() {
            let mut job = self.new_job(self.text.clone());
            let result = self.spawn(Some((&mut job, true)));
            if result.is_err() {
                self.take_terminal(&mut job);
            }
            if let Fork::Parent(pid) = result? {
                job.join(pid);
                return self.finish_foreground(job);
            }
        }
        self.finish_child(|shell| {
            if !shell.redirect(redirects)? {
                shell.status = FAILURE.into();
                return Ok(());
            }
            shell.execute(words, found)
        })
    }

    /// Find a command and, with `set -h`, remember where it was.
    pub fn look_up(&mut self, name: &[u8]) -> Found {
        if name.contains(&b'/') {
            return Found::Path(name.to_vec());
        }
        if !self.option(Opt::HashAll) {
            return search(name, &self.value(b"PATH").unwrap_or_default());
        }
        if let Some((path, uses)) = self.hashed.get_mut(name) {
            if is_executable(path) {
                *uses += 1;
                return Found::Path(path.clone());
            }
            self.hashed.remove(name);
        }
        let found = search(name, &self.value(b"PATH").unwrap_or_default());
        if let Found::Path(path) = &found {
            if path.starts_with(b"/") {
                self.hashed.insert(name.to_vec(), (path.clone(), 1));
            }
        }
        found
    }

    /// Replace the process with a command, or set the status that says why
    /// not.
    pub fn execute(&mut self, words: &[Bytes], found: Found) -> Flow {
        let path = match found {
            Found::Path(path) => path,
            Found::Denied(path) => {
                self.error_about(&path, "Permission denied");
                self.status = CANNOT_EXECUTE.into();
                return Ok(());
            }
            Found::Nothing => {
                self.error_about(&words[0], "command not found");
                self.status = NOT_FOUND.into();
                return Ok(());
            }
        };
        // An argument has no NUL, because the input drops them.
        let strings: Result<Vec<_>, _> = words.iter().cloned().map(CString::new).collect();
        let (Ok(arguments), Ok(own_path)) = (strings, CString::new(path.clone())) else {
            self.error_about(&path, "Invalid argument");
            self.status = CANNOT_EXECUTE.into();
            return Ok(());
        };
        let environment = self.environment();
        let session = self.traps.enter(Session::default());
        self.traps.leave(true);
        let error = sys::execute(&own_path, &arguments, &environment);
        self.traps.leave(false);
        // execve(2) ENOEXEC, which is 8 on these targets.
        const ENOEXEC: i32 = 8;
        let file = Path::new(OsStr::from_bytes(&path));
        if error.raw_os_error() == Some(ENOEXEC) {
            return self.run_script(words, &path);
        }
        // A failed `exec` leaves the session running.
        self.traps.enter(session);
        let reason = if file.is_dir() {
            "Is a directory".to_owned()
        } else if error.kind() == std::io::ErrorKind::NotFound && file.exists() {
            // The interpreter that the file names is missing.
            "cannot execute: required file not found".to_owned()
        } else {
            file_error(&error)
        };
        self.status = if error.kind() == std::io::ErrorKind::NotFound {
            NOT_FOUND.into()
        } else {
            CANNOT_EXECUTE.into()
        };
        self.error_about(&path, &reason);
        Ok(())
    }

    /// Run a file without an interpreter line in a fresh shell.
    fn run_script(&mut self, words: &[Bytes], path: &[u8]) -> Flow {
        let opened = Script::open(path).and_then(|mut script| Ok((script.is_binary()?, script)));
        let (binary, script) = match opened {
            Ok(opened) => opened,
            Err(error) => {
                self.error_about(path, &file_error(&error));
                self.status = CANNOT_EXECUTE.into();
                return Ok(());
            }
        };
        if binary {
            self.error_about(path, "cannot execute binary file: Exec format error");
            self.status = CANNOT_EXECUTE.into();
            return Ok(());
        }
        self.traps.enter_child(false);
        let mut shell = Shell::new(path.to_vec(), words[1..].to_vec());
        for (name, variable) in std::mem::take(&mut self.variables) {
            if variable.export {
                let readonly = false;
                shell.variables.insert(
                    name,
                    Variable {
                        readonly,
                        ..variable
                    },
                );
            }
        }
        shell.foreign = std::mem::take(&mut self.foreign);
        shell.set_startup_variables();
        self.close_own();
        shell.scripts.push(script);
        // Like any command, the file took the place of the process.
        shell.finish_child(|shell| shell.run(&mut Input::script(), ""))
    }
}

/// Give a background command an empty standard input, because without job
/// control it must not take what the user types.
fn read_nothing() {
    if let Ok(null) = fs::File::open("/dev/null") {
        // It opens as 0 when the shell has no standard input.
        let null = null.into_raw_fd();
        let _ = sys::replace(null, 0);
        if null != 0 {
            sys::close(null);
        }
    }
}

/// Whether text has a NUL before its first newline.
pub fn is_binary(text: &[u8]) -> bool {
    let first = text.iter().position(|&b| b == b'\n' || b == 0);
    first.is_some_and(|i| text[i] == 0)
}

pub fn is_executable(path: &[u8]) -> bool {
    let file = Path::new(OsStr::from_bytes(path));
    fs::metadata(file).is_ok_and(|m| m.is_file())
        && bu_sys::check_access(path, bu_sys::Access::EXECUTE).is_ok()
}

/// The candidates for a name in a colon-separated list of directories.
pub fn candidates<'a>(name: &'a [u8], path: &'a [u8]) -> impl Iterator<Item = Bytes> + 'a {
    path.split(|&b| b == b':').map(move |directory| {
        // An empty directory name is the current one.
        let directory = if directory.is_empty() {
            b"."
        } else {
            directory
        };
        let slash: &[u8] = if directory.ends_with(b"/") { b"" } else { b"/" };
        [directory, slash, name].concat()
    })
}

pub fn search(name: &[u8], path: &[u8]) -> Found {
    if name.contains(&b'/') {
        return Found::Path(name.to_vec());
    }
    if name.is_empty() {
        return Found::Nothing;
    }
    let mut denied = None;
    for candidate in candidates(name, path) {
        if is_executable(&candidate) {
            return Found::Path(candidate);
        }
        if denied.is_none() && Path::new(OsStr::from_bytes(&candidate)).is_file() {
            denied = Some(candidate);
        }
    }
    denied.map_or(Found::Nothing, Found::Denied)
}
