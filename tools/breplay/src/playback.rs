use super::read_settings;
use crate::{job::Job, Operation};
use bu_case::{Script, Step, MAX_OUTPUT};
use libvt::TermEmu;
use std::{
    fs::File,
    io::{self, Write},
    process::Command,
};

#[path = "../../../userland/btest/src/screen.rs"]
mod display;

pub(super) fn closed(script: &Script) -> bool {
    matches!(
        script.steps.last(),
        Some(Step::Exit {
            stdout_closed: true,
            ..
        })
    )
}

pub struct Playback<'a> {
    pub job: Option<Job>,
    control: File,
    vt: TermEmu,
    script: &'a Script,
    index: usize,
    launch: usize,
    record: Vec<u8>,
    received: Vec<u8>,
}
impl<'a> Playback<'a> {
    pub fn start(
        script: &'a Script,
        (master, slave): (File, File),
        cmd: &mut Command,
        piped: bool,
    ) -> io::Result<(File, Self)> {
        if !piped {
            cmd.stdin(slave.try_clone().op("duplicate PTY slave")?);
        }
        if closed(script) {
            if piped || script.steps.len() != 1 {
                return Err(io::Error::other("invalid closed PTY stdout"));
            }
            cmd.stdout(crate::unwritable_stdout().op("prepare closed stdout")?);
        } else {
            cmd.stdout(slave.try_clone().op("duplicate PTY slave")?);
        }
        let mut p = Self {
            job: Job::attach(script, cmd)?,
            control: master.try_clone().op("duplicate PTY master")?,
            vt: TermEmu::new_wide(80, 24),
            script,
            index: 0,
            launch: 0,
            record: Vec::new(),
            received: Vec::new(),
        };
        while let Step::Resize { rows, cols } = script.steps[p.index] {
            p.resize(rows, cols)?;
            p.index += 1;
        }
        p.launch = p.index;
        p.settings("before")?;
        Ok((master, p))
    }
    fn resize(&mut self, rows: u16, cols: u16) -> io::Result<()> {
        // a master copy is held for the final settings check.
        super::resize(&self.control, rows, cols).op("resize PTY")?;
        self.vt.resize(cols.into(), rows.into());
        Ok(())
    }
    fn settings(&mut self, phase: &str) -> io::Result<()> {
        let values = read_settings(&self.control)
            .map_err(|e| io::Error::new(e.kind(), format!("{phase} settings: {e}")))?;
        write!(
            self.record,
            "{phase} {}x{} {:x}",
            values[0], values[1], values[2]
        )?;
        for x in &values[3..] {
            write!(self.record, ":{x:x}")?;
        }
        writeln!(self.record)
    }
    pub fn advance(
        &mut self,
        master: &mut Option<File>,
        pid: Option<u32>,
        bytes: &[u8],
        done: bool,
    ) -> io::Result<Option<Vec<u8>>> {
        self.vt.feed(bytes);
        self.received.extend_from_slice(bytes);
        if done {
            self.vt.finish_utf8();
        }
        loop {
            if self.record.len() > MAX_OUTPUT {
                return Err(io::Error::other("terminal capture exceeds 1 MiB"));
            }
            if !self.vt.replies.is_empty() {
                if done {
                    return Err(io::Error::other("terminal closed before input"));
                }
                let tty = master
                    .as_mut()
                    .ok_or_else(|| io::Error::other("terminal closed before input"))?;
                match tty.write(self.vt.replies.make_contiguous()) {
                    Ok(n) => {
                        self.vt.replies.drain(..n);
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                    Err(e) => return Err(e).op("write PTY reply"),
                }
                if !self.vt.replies.is_empty() {
                    return Ok(None);
                }
            }
            let step = &self.script.steps[self.index];
            match step {
                Step::Wait { .. } if display::wait_matches(&self.vt, step) => {
                    self.settings("during")?
                }
                Step::Wait { .. } if done => return Err(io::Error::other("missed terminal wait")),
                Step::Wait { .. } => return Ok(None),
                Step::Screen { colors } => self
                    .record
                    .extend(display::screen(&self.vt, *colors).as_bytes()),
                Step::Send(keys) => self.vt.replies.extend(keys),
                Step::Resize { rows, cols } => self.resize(*rows, *cols)?,
                Step::Signal(_) if pid.is_none() => {
                    return Err(io::Error::other("child exited before signal"))
                }
                Step::Signal(_) if self.index == self.launch && bytes.is_empty() => {
                    return Ok(None)
                }
                Step::Signal(n) => {
                    if let Some(job) = &self.job {
                        job.signal(*n)?;
                    } else {
                        super::signal(pid.unwrap() as i32, *n).op("signal PTY child")?;
                    }
                }
                Step::Stopped => {
                    if pid.is_none() {
                        return Err(io::Error::other("child exited before stop"));
                    }
                    if !self.job.as_ref().unwrap().stopped()? {
                        return Ok(None);
                    }
                    self.settings("stopped")?;
                }
                Step::Exit {
                    terminal_only,
                    output,
                    ..
                } if done => {
                    self.settings("after")?;
                    if *output {
                        self.record.extend(display::bytes(&self.received));
                    } else if !terminal_only {
                        self.record
                            .extend(display::screen(&self.vt, false).as_bytes());
                    }
                    if self.record.len() > MAX_OUTPUT {
                        return Err(io::Error::other("screen too large"));
                    }
                    return Ok(Some(std::mem::take(&mut self.record)));
                }
                Step::Exit { .. } => return Ok(None),
            }
            self.index += 1;
        }
    }
}
