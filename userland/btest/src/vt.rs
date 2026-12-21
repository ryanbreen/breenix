//! Console fixtures run under the privileged supervisor, outside the
//! command's process group, so case termination cannot skip restoration.
use bu_case::{Case, Goldens};
use std::time::{Duration, Instant};

mod terminal {
    use bu_sys::console;
    use std::{fs::File, io, path::Path};

    pub fn open(path: &Path) -> io::Result<File> {
        console::open(path, console::Access::Write, true)
    }
    pub fn active(fd: &File) -> io::Result<u16> {
        Ok(console::state(fd)?.active)
    }
    pub fn next_available(fd: &File) -> io::Result<Option<i32>> {
        let next = console::free(fd)?;
        Ok((next > 0).then_some(next))
    }
    pub fn switch(fd: &File, number: u64) -> io::Result<()> {
        console::activate(fd, number)?;
        console::wait_active(fd, number)
    }
}
use std::{ffi::OsString, fs::File, io, path::Path, process::Command};

pub fn restore(number: &str) -> io::Result<()> {
    let fd = terminal::open(Path::new("/dev/tty0"))?;
    let number = number.parse().map_err(|_| io::ErrorKind::InvalidInput)?;
    terminal::switch(&fd, number)
}

pub struct Console {
    fd: File,
    saved: u16,
    expected: u16,
}

impl Console {
    pub fn prepare(
        case: &Case,
        binary: &Path,
        command: &mut Command,
        args: &mut [OsString],
        golden: &mut Goldens,
        deadline: Instant,
    ) -> io::Result<Option<Self>> {
        let Some(mode) = case.env.get("BTEST_VT") else {
            return Ok(None);
        };
        if case.env.get("BTEST_ROOT").is_none_or(|s| s != "1") {
            return Err(io::Error::other("BTEST_VT requires a privileged suite"));
        }
        if case.script.is_some() || case.env.contains_key("BTEST_TERMINAL") {
            return Err(io::Error::other("BTEST_VT cannot use a pseudo-terminal"));
        }
        let fd = terminal::open(Path::new("/dev/tty0"))?;
        let saved = terminal::active(&fd)?;
        let other = if saved == 2 { 3 } else { 2 };
        let mut console = Self {
            fd,
            saved,
            expected: saved,
        };
        match mode.to_str() {
            Some("switch") => {
                let arg = args
                    .iter_mut()
                    .find(|a| *a == "{other}")
                    .ok_or_else(|| io::Error::other("missing switch target"))?;
                *arg = other.to_string().into();
                console.expected = other;
            }
            Some("active") if golden.out == b"{other}\n" => {
                golden.out = format!("{other}\n").into_bytes();
                console.expected = other;
            }
            Some("next") if golden.out == b"{next}\n" => {
                if let Some(n) = terminal::next_available(&console.fd)? {
                    golden.out = format!("{n}\n").into_bytes();
                } else {
                    golden.out.clear();
                    golden.err = b"{prog}: no free virtual terminal\n".to_vec();
                    golden.status = "1".into();
                }
            }
            Some("unchanged") => {}
            Some("console") if binary.file_name().is_some_and(|n| n == "chvt") => {
                let runner = option_env!("BTEST_SUITE_CONSOLE")
                    .unwrap_or("/usr/libexec/breenix/chvt-console_test");
                // Include spawn time and the suite's remaining budget. The
                // helper needs time to reap the detached probe before cutoff.
                let now = libbreenix::time::now_monotonic()
                    .map_err(|e| io::Error::other(e.to_string()))?;
                let left = deadline.saturating_duration_since(Instant::now());
                let cutoff = now.as_millis() + left.as_millis() as i64;
                *command = Command::new(runner);
                command
                    .arg("--btest-chvt")
                    .arg(&case.id)
                    .arg(binary)
                    .arg(cutoff.to_string());
            }
            _ => return Err(io::Error::other("invalid BTEST_VT case")),
        }
        Ok(Some(console))
    }

    pub fn run<T>(&self, case: &Case, execute: impl FnOnce() -> T) -> io::Result<T> {
        let result = (|| {
            if case.env["BTEST_VT"] == "active" {
                terminal::switch(&self.fd, self.expected.into())?;
            }
            let output = execute();
            let actual = terminal::active(&self.fd)?;
            if actual != self.expected {
                return Err(io::Error::other(format!(
                    "foreground tty{actual}, expected tty{}",
                    self.expected
                )));
            }
            Ok(output)
        })();
        self.restore_foreground()?;
        if terminal::active(&self.fd)? != self.saved {
            return Err(io::Error::other("foreground restoration failed"));
        }
        result
    }

    // A refused VT_ACTIVATE leaves VT_WAITACTIVE asleep (console contract
    // §4.5). Keep the acquisition check in a child with its own cleanup
    // budget, even if the case used up its entire allowance.
    fn restore_foreground(&self) -> io::Result<()> {
        let mut child = Command::new(std::env::current_exe()?)
            .arg("__vt-restore")
            .arg(self.saved.to_string())
            .spawn()?;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = child.try_wait()? {
                return if status.success() {
                    Ok(())
                } else {
                    Err(io::Error::other(format!(
                        "restore tty{}: {status}",
                        self.saved
                    )))
                };
            }
            if Instant::now() >= deadline {
                child.kill()?;
                child.wait()?;
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "foreground restoration",
                ));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
