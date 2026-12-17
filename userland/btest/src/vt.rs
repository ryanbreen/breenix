//! Console fixtures run under the privileged supervisor, outside the
//! command's process group, so case termination cannot skip restoration.
use bu_case::{Case, Goldens};
use bu_sys::vt;
use std::{ffi::OsString, fs::File, io, path::Path, process::Command};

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
        let fd = vt::open(Path::new("/dev/tty0"))?;
        let saved = vt::active(&fd)?;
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
                if let Some(n) = vt::next_available(&console.fd)? {
                    golden.out = format!("{n}\n").into_bytes();
                } else {
                    golden.out.clear();
                    golden.err = b"{prog}: no free virtual terminal\n".to_vec();
                    golden.status = "1".into();
                }
            }
            Some("unchanged") => {}
            Some("console") if binary.file_name().is_some_and(|n| n == "chvt") => {
                let runner = option_env!("BTEST_SUITE_CONSOLE").unwrap_or("/sbin/suite-console");
                *command = Command::new(runner);
                command.arg("--btest-chvt").arg(&case.id).arg(binary);
            }
            _ => return Err(io::Error::other("invalid BTEST_VT case")),
        }
        Ok(Some(console))
    }

    pub fn run<T>(&self, case: &Case, execute: impl FnOnce() -> T) -> io::Result<T> {
        let result = (|| {
            if case.env["BTEST_VT"] == "active" {
                vt::switch(&self.fd, self.expected.into())?;
            }
            let output = execute();
            let actual = vt::active(&self.fd)?;
            if actual != self.expected {
                return Err(io::Error::other(format!(
                    "foreground tty{actual}, expected tty{}",
                    self.expected
                )));
            }
            Ok(output)
        })();
        vt::switch(&self.fd, self.saved.into())?;
        if vt::active(&self.fd)? != self.saved {
            return Err(io::Error::other("foreground restoration failed"));
        }
        result
    }
}
